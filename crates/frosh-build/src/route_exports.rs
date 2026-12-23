//! Reads which names a file under `routes/` exports, so that the generator can
//! wire them or refuse the file. Whether an export has the right type is left
//! to the compiler, which sees it used in the generated module.

use std::fs;
use std::io;
use std::path::Path;

use proc_macro2::Group;
use syn::ext::IdentExt;
use syn::parse::{ParseStream, Parser};
use syn::{Attribute, Ident, Item, Signature, UseTree, Visibility};

use crate::routes::ConventionKind;

#[derive(Debug, PartialEq, Eq)]
struct Export {
    name: String,
    keyword: &'static str,
    public: bool,
}

#[derive(Debug, Default)]
pub(crate) struct RouteExports {
    exports: Vec<Export>,
    /// Glob re-exports, macro calls and items `syn` does not know: each may
    /// export names that cannot be read here.
    unreadable: Vec<String>,
}

impl RouteExports {
    pub(crate) fn read(file: &Path) -> io::Result<Self> {
        let source = fs::read_to_string(file)?;
        let parser = |input: ParseStream| {
            let mut found = Self::default();
            found.scan(input)?;
            Ok(found)
        };
        let parsed = parser.parse_str(source.trim_start_matches('\u{feff}'));
        parsed.map_err(|err| {
            let line = err.span().start().line;
            refuse(file, &format!("cannot be read at line {line}: {err}"))
        })
    }

    fn scan(&mut self, input: ParseStream) -> syn::Result<()> {
        input.call(Attribute::parse_inner)?;
        while !input.is_empty() {
            input.call(Attribute::parse_outer)?;
            let public = !matches!(input.parse()?, Visibility::Inherited);
            if input.fork().parse::<Signature>().is_err() {
                self.push_item(input.parse()?, public);
                continue;
            }
            let signature: Signature = input.parse()?;
            // Not parsed: rustc explains a mistake in a body better.
            input.parse::<Group>()?;
            let keyword = if signature.asyncness.is_some() {
                "async fn"
            } else {
                "fn"
            };
            self.push(&signature.ident, keyword, public);
        }
        Ok(())
    }

    pub(crate) fn contains(&self, name: &str) -> bool {
        self.exports.iter().any(|e| e.public && e.name == name)
    }

    fn push(&mut self, ident: &Ident, keyword: &'static str, public: bool) {
        self.exports.push(Export {
            name: ident.unraw().to_string(),
            keyword,
            public,
        });
    }

    fn push_item(&mut self, item: Item, public: bool) {
        match item {
            Item::Const(item) => self.push(&item.ident, "const", public),
            Item::Static(item) => self.push(&item.ident, "static", public),
            Item::Use(item) => self.push_use(&item.tree, "", public),
            Item::Macro(item) if item.ident.is_none() => {
                let name = item.mac.path.segments.last().map(|s| s.ident.to_string());
                self.unreadable
                    .push(format!("{}!", name.unwrap_or_default()));
            }
            Item::Verbatim(tokens) => self.unreadable.push(tokens.to_string()),
            _ => {}
        }
    }

    fn push_use(&mut self, tree: &UseTree, path: &str, public: bool) {
        match tree {
            UseTree::Path(tree) => {
                self.push_use(&tree.tree, &format!("{path}{}::", tree.ident), public);
            }
            UseTree::Group(group) => {
                for tree in &group.items {
                    self.push_use(tree, path, public);
                }
            }
            // `self` re-exports a module, which nothing here can call.
            UseTree::Name(leaf) if leaf.ident == "self" => {}
            UseTree::Name(leaf) => self.push(&leaf.ident, "use", public),
            UseTree::Rename(leaf) => self.push(&leaf.rename, "use", public),
            UseTree::Glob(_) if public => self.unreadable.push(format!("{path}*")),
            UseTree::Glob(_) => {}
        }
    }

    fn describe(&self, wanted: &[&str]) -> String {
        let names = |public: bool| -> Vec<String> {
            self.exports
                .iter()
                .filter(|e| e.public == public && (public || wanted.contains(&e.name.as_str())))
                .map(|e| format!("`{} {}`", e.keyword, e.name))
                .collect()
        };
        let public = names(true);
        let mut found = if public.is_empty() {
            "It exports no function".to_owned()
        } else {
            format!("It exports {}", public.join(", "))
        };
        let private = names(false);
        if !private.is_empty() {
            found.push_str(&format!(", and {} lacks `pub`", private.join(", ")));
        }
        if !self.unreadable.is_empty() {
            found.push_str(&format!(
                ". `frosh gen` cannot see what `{}` exports: name it with `pub use`",
                self.unreadable.join("`, `")
            ));
        }
        found
    }
}

impl ConventionKind {
    fn exports(self) -> &'static [&'static str] {
        match self {
            Self::App => &["app_wrapper"],
            Self::Layout => &["layout"],
            Self::Middleware => &["middleware", "middlewares"],
            Self::Error => &["error"],
        }
    }

    fn signatures(self) -> &'static str {
        match self {
            Self::App => "`pub fn app_wrapper(ctx: &Context<S>, children: Element) -> Element`",
            Self::Layout => "`pub fn layout(ctx: &Context<S>, children: Element) -> Element`",
            Self::Middleware => {
                "`pub fn middleware() -> SharedMiddleware<S>` or \
                 `pub fn middlewares() -> Vec<SharedMiddleware<S>>`"
            }
            Self::Error => "`pub async fn error(ctx: Context<S>, err: poem::Error) -> Response`",
        }
    }
}

// [spec:frosh:req:routing.convention-exports]
pub(crate) fn convention_export(kind: ConventionKind, file: &Path) -> io::Result<&'static str> {
    let found = RouteExports::read(file)?;
    let wanted = kind.exports();
    refuse_misplaced(&found, wanted, file)?;
    let mut present = wanted.iter().filter(|name| found.contains(name));
    match (present.next(), present.next()) {
        (Some(name), None) => Ok(name),
        (None, _) => Err(refuse(
            file,
            &format!(
                "nothing to apply. {}. Accepted: {}",
                found.describe(wanted),
                kind.signatures()
            ),
        )),
        (Some(one), Some(other)) => Err(refuse(
            file,
            &format!(
                "exports both `{one}` and `{other}`: keep one `pub` and make the other private"
            ),
        )),
    }
}

// [spec:frosh:req:routing.convention-exports]
pub(crate) fn refuse_misplaced(
    found: &RouteExports,
    accepted: &[&str],
    file: &Path,
) -> io::Result<()> {
    for kind in ConventionKind::ALL {
        for name in kind.exports() {
            if found.contains(name) && !accepted.contains(name) {
                return Err(refuse(
                    file,
                    &format!(
                        "exports `{name}`, which is only read from `{}.rs`: move it there, \
                         or make it private if it is a helper",
                        kind.stem()
                    ),
                ));
            }
        }
    }
    Ok(())
}

pub(crate) fn refuse(file: &Path, problem: &str) -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        format!("{}: {problem}", file.display()),
    )
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::convention_export;
    use crate::routes::ConventionKind;

    fn exported(kind: ConventionKind, source: &str) -> Result<&'static str, String> {
        static SEQ: AtomicUsize = AtomicUsize::new(0);
        let file = std::env::temp_dir().join(format!(
            "frosh_exports_{}_{}{}.rs",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed),
            kind.stem()
        ));
        fs::write(&file, source).map_err(|err| err.to_string())?;
        let export = convention_export(kind, &file).map_err(|err| err.to_string());
        let _ = fs::remove_file(&file);
        export
    }

    // [spec:frosh:req:routing.convention-exports/test]
    #[test]
    fn every_way_to_export_middleware_is_found() -> Result<(), String> {
        struct Report {
            found: Vec<(&'static str, Result<&'static str, String>)>,
        }

        fn produce() -> Report {
            let sources = [
                "pub fn middleware() -> M { m() }",
                "//! Docs.\n\n#[cfg(feature = \"auth\")]\n#[inline]\npub(crate) fn middleware() {}",
                "pub(super) const fn middleware<S: Clone>() -> [M<S>; 2] where S: Send { todo!() }",
                "pub fn r#middleware() {}",
                "pub\nfn\nmiddleware() {}",
                "pub use crate::auth::middleware;",
                "pub use crate::auth::{other, sub::{check as middleware}};",
                "pub const middleware: fn() -> M = crate::auth::check;",
                "pub static middleware: fn() -> M = crate::auth::check;",
                "guard!(); pub fn middleware() -> M { m() }",
            ];
            let found = sources.map(|s| (s, exported(ConventionKind::Middleware, s)));
            Report {
                found: found.into(),
            }
        }

        fn assert_report(Report { found }: Report) -> Result<(), String> {
            match found.iter().find(|(_, name)| *name != Ok("middleware")) {
                Some(missed) => Err(format!("expected `middleware` to be found: {missed:?}")),
                None => Ok(()),
            }
        }

        assert_report(produce())
    }

    // [spec:frosh:req:routing.convention-exports/test]
    #[test]
    fn a_convention_file_without_its_export_is_refused() -> Result<(), String> {
        struct Report {
            refusals: Vec<(&'static str, &'static str, Result<&'static str, String>)>,
        }

        fn produce() -> Report {
            use ConventionKind::{App, Error, Layout, Middleware};
            let cases = [
                (Middleware, "//! Marker.", "exports no function"),
                (
                    Middleware,
                    "fn middleware() {}",
                    "`fn middleware` lacks `pub`",
                ),
                (Middleware, "use crate::auth::middlewares;", "lacks `pub`"),
                (Middleware, "pub fn guard() {}", "It exports `fn guard`"),
                (
                    Middleware,
                    "pub use crate::auth::*;",
                    "what `crate::auth::*` exports",
                ),
                (Middleware, "crate::guard! {}", "what `guard!` exports"),
                (
                    Middleware,
                    "pub mod a { pub fn middleware() {} }",
                    "no function",
                ),
                (Middleware, "/*\npub fn middleware() {}\n*/", "no function"),
                (
                    Middleware,
                    "pub fn middleware() {} pub fn middlewares() {}",
                    "exports both `middleware` and `middlewares`",
                ),
                (
                    Middleware,
                    "\npub fn middleware(",
                    "cannot be read at line 2",
                ),
                (Layout, "pub fn wrapper() {}", "Accepted: `pub fn layout("),
                (App, "pub fn app() {}", "Accepted: `pub fn app_wrapper("),
                (
                    Error,
                    "pub async fn page() {}",
                    "It exports `async fn page`",
                ),
                (
                    Layout,
                    "pub fn layout() {} pub fn middleware() {}",
                    "`middleware`, which is only read from `_middleware.rs`",
                ),
            ];
            let refusals = cases.map(|(kind, source, why)| (source, why, exported(kind, source)));
            Report {
                refusals: refusals.into(),
            }
        }

        fn assert_report(Report { refusals }: Report) -> Result<(), String> {
            for (source, why, outcome) in refusals {
                let refusal = outcome.err().ok_or(format!("{source:?} was accepted"))?;
                if !refusal.contains(why) || !refusal.contains("frosh_exports_") {
                    return Err(format!("expected the file and {why:?}: {refusal}"));
                }
            }
            Ok(())
        }

        assert_report(produce())
    }
}
