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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Reach {
    Private,
    Crate,
    Public,
}

impl From<Visibility> for Reach {
    fn from(visibility: Visibility) -> Self {
        match visibility {
            Visibility::Inherited => Self::Private,
            Visibility::Restricted(_) => Self::Crate,
            Visibility::Public(_) => Self::Public,
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
struct Export {
    name: String,
    keyword: &'static str,
    reach: Reach,
}

/// In the order the generated router is told of them.
pub(crate) const ROUTE_EXPORTS: [&str; 9] = [
    "config", "page", "get", "head", "post", "put", "patch", "delete", "sitemap",
];

const UNROUTED_METHODS: [&str; 3] = ["connect", "options", "trace"];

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
            let reach = Reach::from(input.parse::<Visibility>()?);
            if input.fork().parse::<Signature>().is_err() {
                self.push_item(input.parse()?, reach);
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
            self.push(&signature.ident, keyword, reach);
        }
        Ok(())
    }

    pub(crate) fn contains(&self, name: &str) -> bool {
        self.exports
            .iter()
            .any(|e| e.reach != Reach::Private && e.name == name)
    }

    fn push(&mut self, ident: &Ident, keyword: &'static str, reach: Reach) {
        self.exports.push(Export {
            name: ident.unraw().to_string(),
            keyword,
            reach,
        });
    }

    fn push_item(&mut self, item: Item, reach: Reach) {
        match item {
            Item::Const(item) => self.push(&item.ident, "const", reach),
            Item::Static(item) => self.push(&item.ident, "static", reach),
            Item::Use(item) => self.push_use(&item.tree, "", reach),
            Item::Macro(item) if item.ident.is_none() => {
                let name = item.mac.path.segments.last().map(|s| s.ident.to_string());
                self.unreadable
                    .push(format!("{}!", name.unwrap_or_default()));
            }
            Item::Verbatim(tokens) => self.unreadable.push(tokens.to_string()),
            _ => {}
        }
    }

    fn push_use(&mut self, tree: &UseTree, path: &str, reach: Reach) {
        match tree {
            UseTree::Path(tree) => {
                self.push_use(&tree.tree, &format!("{path}{}::", tree.ident), reach);
            }
            UseTree::Group(group) => {
                for tree in &group.items {
                    self.push_use(tree, path, reach);
                }
            }
            // `self` re-exports a module, which nothing here can call.
            UseTree::Name(leaf) if leaf.ident == "self" => {}
            UseTree::Name(leaf) => self.push(&leaf.ident, "use", reach),
            UseTree::Rename(leaf) => self.push(&leaf.rename, "use", reach),
            UseTree::Glob(_) if reach != Reach::Private => self.unreadable.push(format!("{path}*")),
            UseTree::Glob(_) => {}
        }
    }

    fn describe(&self, wanted: &[&str]) -> String {
        let names = |private: bool| -> Vec<String> {
            self.exports
                .iter()
                .filter(|e| (e.reach == Reach::Private) == private)
                .filter(|e| !private || wanted.contains(&e.name.as_str()))
                .map(|e| format!("`{} {}`", e.keyword, e.name))
                .collect()
        };
        let exported = names(false);
        let mut found = if exported.is_empty() {
            "It exports no function".to_owned()
        } else {
            format!("It exports {}", exported.join(", "))
        };
        let private = names(true);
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
pub(crate) fn convention_export(
    kind: ConventionKind,
    file: &Path,
) -> io::Result<(&'static str, RouteExports)> {
    let found = RouteExports::read(file)?;
    let wanted = kind.exports();
    refuse_unwired(&found, wanted, file)?;
    let mut present = wanted.iter().filter(|name| found.contains(name));
    match (present.next(), present.next()) {
        (Some(name), None) => Ok((name, found)),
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

// [spec:frosh:req:routing.route-exports]
pub(crate) fn route_exports(file: &Path) -> io::Result<RouteExports> {
    let found = RouteExports::read(file)?;
    refuse_unwired(&found, &ROUTE_EXPORTS, file)?;
    let answers = |name: &&&str| !["config", "sitemap"].contains(*name);
    let mut handlers = ROUTE_EXPORTS.iter().filter(answers);
    if handlers.any(|name| found.contains(name)) {
        return Ok(found);
    }
    let problem = format!(
        "nothing to serve. {}. Accepted: `pub async fn page(ctx: Context<S>) -> Element` or \
         a handler named `get`, `head`, `post`, `put`, `patch` or `delete`. A helper module \
         belongs in a file or directory whose name starts with `_`",
        found.describe(&ROUTE_EXPORTS)
    );
    Err(refuse(file, &problem))
}

// [spec:frosh:req:routing.convention-exports]
// [spec:frosh:req:routing.route-exports]
fn refuse_unwired(found: &RouteExports, accepted: &[&str], file: &Path) -> io::Result<()> {
    let exports = found.exports.iter().filter(|e| e.reach != Reach::Private);
    for Export {
        name,
        keyword,
        reach,
    } in exports
    {
        let name = name.as_str();
        if accepted.contains(&name) {
            continue;
        }
        let convention = ConventionKind::ALL
            .into_iter()
            .find(|kind| kind.exports().contains(&name));
        let home = match convention {
            Some(kind) => Some(format!("`{}.rs`", kind.stem())),
            None if ROUTE_EXPORTS.contains(&name) => Some("a route file".to_owned()),
            None => None,
        };
        let unknown =
            *reach == Reach::Public && (*keyword == "async fn" || UNROUTED_METHODS.contains(&name));
        let constant =
            matches!(*keyword, "const" | "static") && name.eq_ignore_ascii_case("config");
        let problem = if let Some(home) = home {
            format!(
                "exports `{name}`, which is only read from {home}: move it there, or make it \
                 private if it is a helper"
            )
        } else if unknown {
            format!(
                "exports `{keyword} {name}`, which the router would never call: it takes `{}`. \
                 Make a helper private or `pub(crate)`",
                accepted.join("`, `")
            )
        } else if constant {
            format!(
                "exports `{keyword} {name}`, which is not read: a route is configured by \
                 `pub fn config() -> RouteConfig`"
            )
        } else {
            continue;
        };
        return Err(refuse(file, &problem));
    }
    Ok(())
}

/// Two globs that both bring a name in make every use of it an error, so this
/// code stops compiling when `module` exports a name that is not seen here.
// [spec:frosh:req:routing.route-exports]
pub(crate) fn hidden_exports_check(module: &str, exports: &RouteExports) -> String {
    if exports.unreadable.is_empty() {
        return String::new();
    }
    let conventions = ConventionKind::ALL
        .into_iter()
        .flat_map(ConventionKind::exports);
    let mut unseen: Vec<&str> = conventions.chain(&ROUTE_EXPORTS).copied().collect();
    unseen.retain(|name| !exports.contains(name));
    let stubs: String = unseen
        .iter()
        .map(|name| format!("        pub fn {name}() {{}}\n"))
        .collect();
    let uses: String = unseen
        .iter()
        .map(|name| format!("    let _ = {name};\n"))
        .collect();
    let hidden = exports.unreadable.join("`, `").replace('\n', " ");
    format!(
        "\n// `frosh gen` cannot see what `{hidden}` exports from `{module}`. An error here\n\
         // says that a name is ambiguous: `{module}` does export it, and the router would\n\
         // not use it. Export it by name.\n\
         #[cfg(server)]\n\
         #[allow(unused_imports)]\n\
         const _: () = {{\n    mod not_seen {{\n{stubs}    }}\n    use not_seen::*;\n\n    \
         use {module}::*;\n\n{uses}}};\n"
    )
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

    use super::{convention_export, hidden_exports_check, route_exports};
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
        let export = convention_export(kind, &file)
            .map(|(name, _)| name)
            .map_err(|err| err.to_string());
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
                    "pub async fn handle() {}",
                    "never call: it takes `error`",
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

    fn compile_beside_checks(files: &[(&str, &str)]) -> std::io::Result<String> {
        let root = std::env::temp_dir().join(format!("frosh_hidden_{}", std::process::id()));
        fs::create_dir_all(root.join("src"))?;
        let mut lib = String::new();
        for (module, source) in files {
            let file = root.join(format!("src/{module}.rs"));
            fs::write(&file, source)?;
            let check = hidden_exports_check(module, &route_exports(&file)?);
            lib.push_str(&format!("pub mod {module};\n{check}"));
        }
        fs::write(root.join("src/lib.rs"), lib)?;
        fs::write(
            root.join("Cargo.toml"),
            "[package]\nname = \"hidden\"\nedition = \"2024\"\n\n[workspace]\n",
        )?;
        // With its own Cargo home it does not wait for other builds' locks.
        let output = std::process::Command::new(env!("CARGO"))
            .args(["check", "--offline", "--quiet"])
            .env("CARGO_HOME", root.join("home"))
            .env("CARGO_TARGET_DIR", root.join("target"))
            .env("CARGO_ENCODED_RUSTFLAGS", "--cfg\u{1f}server")
            .current_dir(&root)
            .output()?;
        fs::remove_dir_all(&root)?;
        Ok(String::from_utf8_lossy(&output.stderr).into_owned())
    }

    // [spec:frosh:req:routing.route-exports/test]
    #[test]
    fn a_hidden_handler_does_not_compile() -> Result<(), String> {
        struct Report {
            errors: std::io::Result<String>,
        }

        fn produce() -> Report {
            let from_macro = "macro_rules! handlers {\n\
                              ($($name:ident)*) => { $(pub async fn $name() {})* }\n\
                              }\n\
                              handlers!(post);\n\
                              pub async fn get() {}\n";
            let from_glob = "mod shared {\n\
                             pub async fn get() {}\n\
                             pub async fn patch() {}\n\
                             }\n\
                             pub use shared::*;\n\
                             pub use shared::get;\n";
            let nothing_hidden = "thread_local!(static HITS: u8 = 0);\n\
                                  pub async fn get() {}\n\
                                  fn put() {}\n";
            Report {
                errors: compile_beside_checks(&[
                    ("from_macro", from_macro),
                    ("from_glob", from_glob),
                    ("nothing_hidden", nothing_hidden),
                ]),
            }
        }

        fn assert_report(Report { errors }: Report) -> Result<(), String> {
            let errors = errors.map_err(|err| err.to_string())?;
            let ambiguous: Vec<&str> = errors
                .lines()
                .filter(|line| line.starts_with("error[E0659]"))
                .collect();
            let expected =
                ["post", "patch"].map(|name| format!("error[E0659]: `{name}` is ambiguous"));
            if ambiguous != expected {
                return Err(format!("expected the two hidden handlers: {errors}"));
            }
            Ok(())
        }

        assert_report(produce())
    }
}
