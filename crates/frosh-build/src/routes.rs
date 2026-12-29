use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;
use std::fs;
use std::io;
use std::path::{MAIN_SEPARATOR, Path, PathBuf};

use toml_edit::DocumentMut;

use crate::island_folders::{declare_island_folders, island_folders};
use crate::route_exports::{
    ROUTE_EXPORTS, RouteExports, convention_export, hidden_exports_check, refuse, route_exports,
};
use crate::route_names::{field_ident, is_valid_param_name, params_struct_name, route_mod_ident};
use crate::rustfmt::{self, formatted, is_same_code};
use crate::source_files::files_with_extension;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Segment {
    Static(String),
    Dynamic(String),
    Optional(String),
    CatchAll(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConventionKind {
    App,
    Layout,
    Middleware,
    Error,
}

impl ConventionKind {
    pub(crate) const ALL: [Self; 4] = [Self::App, Self::Layout, Self::Middleware, Self::Error];

    pub(crate) fn stem(self) -> &'static str {
        match self {
            Self::App => "_app",
            Self::Layout => "_layout",
            Self::Middleware => "_middleware",
            Self::Error => "_error",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ParsedSegment {
    Index,
    Group(String),
    Convention(ConventionKind),
    Ignored,
    Segment(Segment),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DiscoveredRoute {
    pub url_pattern: String,
    pub segments: Vec<Segment>,
    pub param_names: Vec<String>,
    pub source_file: PathBuf,
    pub module_path: String,
    pub app_wrapper: Option<String>,
    pub layouts: Vec<String>,
    pub middlewares: Vec<String>,
    pub error_handler: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RouteTree {
    pub routes_root: PathBuf,
    pub routes: Vec<DiscoveredRoute>,
    /// Directories whose unmatched URLs an `_error.rs` answers.
    pub boundaries: Vec<DiscoveredRoute>,
    pub rerun_paths: Vec<PathBuf>,
    pub convention_files: BTreeMap<String, (ConventionKind, PathBuf)>,
}

fn unusable_param(stem: &str) -> String {
    format!("invalid parameter `{stem}`: it names a Rust field, such as `post_id` or `type`")
}

// [spec:frosh:syn:routing.file-conventions]
pub fn parse_route_segment(stem: &str) -> Result<ParsedSegment, String> {
    if stem.is_empty() {
        return Err("empty route segment".to_owned());
    }
    match stem {
        "index" => return Ok(ParsedSegment::Index),
        "_islands" => return Ok(ParsedSegment::Ignored),
        _ => {}
    }
    for kind in ConventionKind::ALL {
        if stem == kind.stem() {
            return Ok(ParsedSegment::Convention(kind));
        }
        let folded = stem.to_ascii_lowercase();
        if folded.strip_suffix('s').unwrap_or(&folded) == kind.stem() {
            return Err(format!(
                "`{stem}` is not read, but `{}` is: use that name, or another one for a helper",
                kind.stem()
            ));
        }
    }

    if let Some(inner) = stem.strip_prefix('(').and_then(|s| s.strip_suffix(')')) {
        if inner.is_empty() || inner.contains(['(', ')']) {
            return Err(format!("invalid route group `{stem}`"));
        }
        return Ok(ParsedSegment::Group(inner.to_owned()));
    }
    if stem.starts_with('(') || stem.ends_with(')') {
        return Err(format!("unbalanced group delimiter in `{stem}`"));
    }

    // [spec:frosh:req:routing.optional-segments]
    if let Some(inner) = stem.strip_prefix("[[").and_then(|s| s.strip_suffix("]]")) {
        if !is_valid_param_name(inner) {
            return Err(unusable_param(stem));
        }
        return Ok(ParsedSegment::Segment(Segment::Optional(inner.to_owned())));
    }

    if let Some(inner) = stem.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
        if let Some(rest) = inner.strip_prefix("...") {
            if !is_valid_param_name(rest) {
                return Err(unusable_param(stem));
            }
            return Ok(ParsedSegment::Segment(Segment::CatchAll(rest.to_owned())));
        }
        if !is_valid_param_name(inner) {
            return Err(unusable_param(stem));
        }
        return Ok(ParsedSegment::Segment(Segment::Dynamic(inner.to_owned())));
    }
    if stem.contains('[') || stem.contains(']') {
        return Err(format!("unbalanced bracket in `{stem}`"));
    }

    if stem.starts_with('_') {
        return Ok(ParsedSegment::Ignored);
    }
    if stem.starts_with([':', '*']) {
        return Err(format!(
            "`{stem}` looks like a parameter: write `[name]` or `[...name]`"
        ));
    }

    Ok(ParsedSegment::Segment(Segment::Static(stem.to_owned())))
}

#[derive(Clone, Default)]
struct ScopeContext {
    segments: Vec<Segment>,
    app_wrapper: Option<String>,
    layouts: Vec<String>,
    middlewares: Vec<String>,
    error_handler: Option<String>,
}

/// The boundary `dir` needs for its unmatched URLs. A directory whose files add
/// nothing to an ancestor's boundary shares that one.
// [spec:frosh:req:routing.unmatched-errors]
fn directory_boundary(
    project_root: &Path,
    dir: &Path,
    scope: &ScopeContext,
    known: &[DiscoveredRoute],
) -> Option<DiscoveredRoute> {
    scope.error_handler.as_ref()?;
    let boundary = DiscoveredRoute {
        url_pattern: format_url_pattern(&scope.segments),
        segments: scope.segments.clone(),
        param_names: param_names(&scope.segments),
        source_file: dir.to_path_buf(),
        module_path: file_to_module(project_root, dir),
        app_wrapper: scope.app_wrapper.clone(),
        layouts: scope.layouts.clone(),
        middlewares: scope.middlewares.clone(),
        error_handler: scope.error_handler.clone(),
    };
    let inherited = known
        .iter()
        .filter(|ancestor| scope.segments.starts_with(&ancestor.segments))
        .max_by_key(|ancestor| ancestor.segments.len());
    let adds_nothing = inherited.is_some_and(|ancestor| {
        ancestor.app_wrapper == boundary.app_wrapper
            && ancestor.layouts == boundary.layouts
            && ancestor.middlewares == boundary.middlewares
            && ancestor.error_handler == boundary.error_handler
    });
    (!adds_nothing).then_some(boundary)
}

fn param_names(segments: &[Segment]) -> Vec<String> {
    segments
        .iter()
        .filter_map(|segment| match segment {
            Segment::Dynamic(name) | Segment::Optional(name) | Segment::CatchAll(name) => {
                Some(name.clone())
            }
            Segment::Static(_) => None,
        })
        .collect()
}

fn file_to_module(root: &Path, file: &Path) -> String {
    let rel = file.strip_prefix(root).unwrap_or(file);
    let mut parts: Vec<String> = rel
        .components()
        .map(|c| c.as_os_str().to_string_lossy().into_owned())
        .collect();
    if parts.first().map(String::as_str) == Some("src") {
        parts.remove(0);
    }
    if let Some(last) = parts.last_mut()
        && let Some(stem) = last.strip_suffix(".rs")
    {
        *last = stem.to_owned();
    }
    parts.join("::")
}

fn format_url_pattern(segments: &[Segment]) -> String {
    if segments.is_empty() {
        return "/".to_owned();
    }
    let mut out = String::new();
    for seg in segments {
        out.push('/');
        match seg {
            Segment::Static(s) => out.push_str(s),
            Segment::Dynamic(name) => {
                out.push(':');
                out.push_str(name);
            }
            Segment::Optional(name) => {
                out.push(':');
                out.push_str(name);
                out.push('?');
            }
            Segment::CatchAll(name) => {
                out.push('*');
                out.push_str(name);
            }
        }
    }
    out
}

/// Equal for two routes that answer the same URLs: a parameter's name does not
/// decide what it matches.
fn url_shape(segments: &[Segment]) -> Vec<&str> {
    segments
        .iter()
        .map(|segment| match segment {
            Segment::Static(text) => text.as_str(),
            Segment::Dynamic(_) => "[]",
            Segment::Optional(_) => "[[]]",
            Segment::CatchAll(_) => "[...]",
        })
        .collect()
}

fn segment_rank(seg: &Segment) -> u8 {
    match seg {
        Segment::Static(_) => 0,
        Segment::Dynamic(_) => 1,
        Segment::Optional(_) => 2,
        Segment::CatchAll(_) => 3,
    }
}

fn compare_routes(a: &DiscoveredRoute, b: &DiscoveredRoute) -> std::cmp::Ordering {
    for (sa, sb) in a.segments.iter().zip(b.segments.iter()) {
        let ord = segment_rank(sa).cmp(&segment_rank(sb));
        if ord != std::cmp::Ordering::Equal {
            return ord;
        }
        let text_ord = match (sa, sb) {
            (Segment::Static(x), Segment::Static(y))
            | (Segment::Dynamic(x), Segment::Dynamic(y))
            | (Segment::Optional(x), Segment::Optional(y))
            | (Segment::CatchAll(x), Segment::CatchAll(y)) => x.cmp(y),
            _ => std::cmp::Ordering::Equal,
        };
        if text_ord != std::cmp::Ordering::Equal {
            return text_ord;
        }
    }
    a.segments
        .len()
        .cmp(&b.segments.len())
        .then_with(|| a.module_path.cmp(&b.module_path))
}

fn walk_dir(
    project_root: &Path,
    dir: &Path,
    parent_scope: &ScopeContext,
    tree: &mut RouteTree,
) -> io::Result<()> {
    if !dir.is_dir() {
        return Ok(());
    }
    tree.rerun_paths.push(dir.to_path_buf());

    let mut entries: Vec<PathBuf> = fs::read_dir(dir)?
        .collect::<Result<Vec<_>, _>>()?
        .into_iter()
        .map(|e| e.path())
        .collect();
    entries.sort();

    let mut scope = parent_scope.clone();
    let mut route_files = Vec::new();
    let mut subdirs = Vec::new();

    for path in entries {
        if path.is_dir() {
            subdirs.push(path);
            continue;
        }
        if path.extension().and_then(|e| e.to_str()) != Some("rs") || !path.is_file() {
            continue;
        }
        tree.rerun_paths.push(path.clone());
        let stem = path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or_default();
        if stem == "mod" {
            if dir == tree.routes_root {
                continue;
            }
            let problem = "is not a route file: name it `index.rs`, or keep helper modules in a \
                           directory whose name starts with `_`";
            return Err(refuse(&path, problem));
        }
        let parsed = parse_route_segment(stem).map_err(|problem| refuse(&path, &problem))?;
        let module_path = file_to_module(project_root, &path);

        match parsed {
            ParsedSegment::Convention(kind) => {
                tree.convention_files
                    .insert(module_path.clone(), (kind, path));
                match kind {
                    ConventionKind::App => scope.app_wrapper = Some(module_path),
                    ConventionKind::Layout => scope.layouts.push(module_path),
                    ConventionKind::Middleware => scope.middlewares.push(module_path),
                    ConventionKind::Error => scope.error_handler = Some(module_path),
                }
            }
            ParsedSegment::Ignored | ParsedSegment::Group(_) => {}
            ParsedSegment::Index => {
                route_files.push((path, module_path, None));
            }
            ParsedSegment::Segment(seg) => {
                route_files.push((path, module_path, Some(seg)));
            }
        }
    }

    for (path, module_path, tail) in route_files {
        let mut segments = scope.segments.clone();
        if let Some(seg) = tail {
            segments.push(seg);
        }
        let param_names = param_names(&segments);
        let mut names = BTreeSet::new();
        if let Some(twice) = param_names.iter().find(|name| !names.insert(*name)) {
            let problem = format!("uses the parameter name `{twice}` twice in one URL");
            return Err(refuse(&path, &problem));
        }
        let url_pattern = format_url_pattern(&segments);
        tree.routes.push(DiscoveredRoute {
            url_pattern,
            segments,
            param_names,
            source_file: path,
            module_path,
            app_wrapper: scope.app_wrapper.clone(),
            layouts: scope.layouts.clone(),
            middlewares: scope.middlewares.clone(),
            error_handler: scope.error_handler.clone(),
        });
    }

    let dir_name = dir.file_name().and_then(|s| s.to_str()).unwrap_or_default();
    // A route group has no URL of its own, so none is unmatched under it.
    let is_group = matches!(parse_route_segment(dir_name), Ok(ParsedSegment::Group(_)));
    if !is_group {
        let boundary = directory_boundary(project_root, dir, &scope, &tree.boundaries);
        tree.boundaries.extend(boundary);
    }

    for subdir in subdirs {
        let name = subdir
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or_default();
        let parsed = parse_route_segment(name).map_err(|problem| refuse(&subdir, &problem))?;
        match parsed {
            ParsedSegment::Ignored => continue,
            ParsedSegment::Convention(kind) => {
                // Beside the file it can hold helpers; alone, it was meant as one.
                if !dir.join(format!("{}.rs", kind.stem())).is_file() {
                    let problem = format!("is a directory, and only `{}.rs` is read", kind.stem());
                    return Err(refuse(&subdir, &problem));
                }
            }
            ParsedSegment::Group(_) | ParsedSegment::Index => {
                walk_dir(project_root, &subdir, &scope, tree)?;
            }
            ParsedSegment::Segment(seg) => {
                let mut child_scope = scope.clone();
                child_scope.segments.push(seg);
                walk_dir(project_root, &subdir, &child_scope, tree)?;
            }
        }
    }

    Ok(())
}

pub(crate) fn routes_root(project_root: &Path) -> PathBuf {
    let in_src = project_root.join("src/routes");
    if in_src.is_dir() {
        in_src
    } else {
        project_root.join("routes")
    }
}

// [spec:frosh:req:routing.codegen-determinism]
pub fn scan_routes(project_root: &Path) -> io::Result<RouteTree> {
    let routes_root = routes_root(project_root);

    let mut tree = RouteTree {
        routes_root: routes_root.clone(),
        ..RouteTree::default()
    };
    // `walk_dir` has no end where links form a circle, which this refuses.
    files_with_extension(&routes_root, "rs")?;
    walk_dir(
        project_root,
        &routes_root,
        &ScopeContext::default(),
        &mut tree,
    )?;
    tree.routes.sort_by(compare_routes);
    tree.rerun_paths.sort();
    tree.rerun_paths.dedup();
    Ok(tree)
}

pub fn format_rerun_directives(tree: &RouteTree) -> Vec<String> {
    tree.rerun_paths
        .iter()
        .map(|p| format!("cargo:rerun-if-changed={}", p.display()))
        .collect()
}

// [spec:frosh:req:routing.typed-params]
// [spec:frosh:req:routing.optional-segments]
// [spec:frosh:req:routing.generated-names]
// [spec:frosh:req:cli.generated-cfgs]
pub fn generate_typed_params(tree: &RouteTree) -> String {
    let mut out = String::new();
    let mut used = BTreeSet::new();
    for r in &tree.routes {
        if r.param_names.is_empty() {
            continue;
        }
        let optional_params: BTreeSet<&str> = r
            .segments
            .iter()
            .filter_map(|s| match s {
                Segment::Optional(n) => Some(n.as_str()),
                _ => None,
            })
            .collect();
        let struct_name = params_struct_name(r, &mut used);
        out.push_str(&format!(
            "#[allow(dead_code, non_snake_case)]\n#[derive(Clone, Debug, PartialEq, Eq)]\npub struct {struct_name} {{\n"
        ));
        for p in &r.param_names {
            let field = field_ident(p);
            if optional_params.contains(p.as_str()) {
                out.push_str(&format!("    pub {field}: Option<String>,\n"));
            } else {
                out.push_str(&format!("    pub {field}: String,\n"));
            }
        }
        out.push_str("}\n\n");
        out.push_str(&format!(
            "#[allow(dead_code)]\nimpl {struct_name} {{\n    pub fn from_map(map: &::std::collections::HashMap<String, String>) -> Result<Self, String> {{\n        Ok(Self {{\n"
        ));
        for p in &r.param_names {
            let field = field_ident(p);
            if optional_params.contains(p.as_str()) {
                out.push_str(&format!("            {field}: map.get({p:?}).cloned(),\n"));
            } else {
                out.push_str(&format!(
                    "            {field}: map\n                .get({p:?})\n                .cloned()\n                .ok_or_else(|| \"missing param `{p}`\".to_owned())?,\n"
                ));
            }
        }
        out.push_str("        })\n    }\n}\n\n");
        out.push_str(&format!(
            "#[cfg(server)]\nimpl ::frosh::FromParams for {struct_name} {{\n    fn from_params(\n        map: &::std::collections::HashMap<String, String>,\n    ) -> Result<Self, ::frosh::HttpError> {{\n        Self::from_map(map).map_err(|msg| {{\n            ::frosh::HttpError::new(::frosh::poem::http::StatusCode::BAD_REQUEST, msg)\n        }})\n    }}\n}}\n\n"
        ));
    }
    out
}

// [spec:frosh:req:routing.codegen-determinism]
pub fn generate_routes_manifest(tree: &RouteTree) -> String {
    let mut out = generate_typed_params(tree);
    out.push_str(
        "#[allow(dead_code)]\n#[derive(Clone, Copy, Debug, PartialEq, Eq)]\npub struct RouteManifestEntry {\n    pub url_pattern: &'static str,\n    pub module_path: &'static str,\n    pub params: &'static [&'static str],\n    pub app_wrapper: Option<&'static str>,\n    pub layouts: &'static [&'static str],\n    pub middlewares: &'static [&'static str],\n    pub error_handler: Option<&'static str>,\n}\n\n#[allow(dead_code)]\npub const ROUTE_MANIFEST: &[RouteManifestEntry] = &[\n",
    );
    for r in &tree.routes {
        let params: Vec<String> = r.param_names.iter().map(|p| format!("{p:?}")).collect();
        let layouts: Vec<String> = r.layouts.iter().map(|l| format!("{l:?}")).collect();
        let mws: Vec<String> = r.middlewares.iter().map(|m| format!("{m:?}")).collect();
        out.push_str(&format!(
            "    RouteManifestEntry {{\n        url_pattern: {:?},\n        module_path: {:?},\n        params: &[{}],\n        app_wrapper: {:?},\n        layouts: &[{}],\n        middlewares: &[{}],\n        error_handler: {:?},\n    }},\n",
            r.url_pattern,
            r.module_path,
            params.join(", "),
            r.app_wrapper,
            layouts.join(", "),
            mws.join(", "),
            r.error_handler,
        ));
    }
    out.push_str("];\n");
    out
}

pub const GENERATED_ROUTES_HEADER: &str = "// @generated by frosh";

fn relative_path(routes_root: &Path, file_path: &Path) -> io::Result<String> {
    let rel = file_path
        .strip_prefix(routes_root)
        .map(Path::to_path_buf)
        .or_else(|_| {
            let canon_root =
                fs::canonicalize(routes_root).unwrap_or_else(|_| routes_root.to_path_buf());
            let canon_file =
                fs::canonicalize(file_path).unwrap_or_else(|_| file_path.to_path_buf());
            canon_file
                .strip_prefix(&canon_root)
                .map(Path::to_path_buf)
                .map_err(|_| {
                    io::Error::new(
                        io::ErrorKind::InvalidInput,
                        format!(
                            "route file `{}` is outside routes root `{}`",
                            file_path.display(),
                            routes_root.display()
                        ),
                    )
                })
        })?;
    Ok(rel.to_string_lossy().replace(MAIN_SEPARATOR, "/"))
}

// [spec:frosh:req:routing.generated-module+1]
// [spec:frosh:req:cli.generated-names]
pub fn detect_frosh_state_type(project_root: &Path) -> io::Result<Option<String>> {
    let manifest_path = project_root.join("Cargo.toml");
    let contents = match fs::read_to_string(&manifest_path) {
        Ok(text) => text,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(err),
    };
    let manifest: DocumentMut = contents
        .parse()
        .map_err(|err| refuse(&manifest_path, &format!("is not valid TOML: {err}")))?;
    let state = manifest
        .get("package")
        .and_then(|package| package.get("metadata")?.get("frosh")?.get("state"));
    let Some(state) = state else {
        return Ok(None);
    };
    // The text is pasted into a line of code, where a comment hides the rest.
    match state.as_str() {
        Some(name) if syn::parse_str::<syn::Type>(name).is_ok() && !name.contains(['/', '\n']) => {
            Ok(Some(name.to_owned()))
        }
        _ => Err(refuse(
            &manifest_path,
            "`state` under `[package.metadata.frosh]` is not a Rust type, such as \
             \"crate::state::AppState\"",
        )),
    }
}

#[derive(Default)]
struct RouteModules {
    /// Relative path by module name: rustfmt wants `mod` items sorted.
    declarations: BTreeMap<String, String>,
    /// Keyed by the file's module path, as `DiscoveredRoute` refers to it.
    conventions: BTreeMap<String, String>,
    /// In the order of `RouteTree::routes`.
    routes: Vec<(String, RouteExports)>,
    hidden_exports_checks: String,
}

impl RouteModules {
    // [spec:frosh:req:routing.convention-exports]
    // [spec:frosh:req:routing.route-exports]
    fn read(tree: &RouteTree) -> io::Result<Self> {
        // These names are the ones that apps import from.
        let mut used = BTreeSet::from_iter(island_folders(&tree.routes_root)?.into_values());
        let mut modules = Self::default();
        for (module_path, (kind, file)) in &tree.convention_files {
            let (export, exports) = convention_export(*kind, file)?;
            let ident = modules.declare(tree, file, &exports, &mut used)?;
            let function = format!("{ident}::{export}");
            modules.conventions.insert(module_path.clone(), function);
        }
        let mut served = BTreeMap::new();
        for route in &tree.routes {
            let file = &route.source_file;
            if let Some(other) = served.insert(url_shape(&route.segments), file) {
                let problem = format!("answers the same URLs as {}", other.display());
                return Err(refuse(file, &problem));
            }
            let exports = route_exports(file)?;
            let ident = modules.declare(tree, file, &exports, &mut used)?;
            modules.routes.push((ident, exports));
        }
        Ok(modules)
    }

    fn declare(
        &mut self,
        tree: &RouteTree,
        file: &Path,
        exports: &RouteExports,
        used: &mut BTreeSet<String>,
    ) -> io::Result<String> {
        let rel = relative_path(&tree.routes_root, file)?;
        let ident = route_mod_ident(&rel, used);
        self.hidden_exports_checks
            .push_str(&hidden_exports_check(&ident, exports));
        self.declarations.insert(ident.clone(), rel);
        Ok(ident)
    }

    // [spec:frosh:req:routing.auto-router-codegen]
    // [spec:frosh:req:ssr.context-layouts]
    fn bind_route(
        &self,
        register: &str,
        route: &DiscoveredRoute,
        ident: &str,
        exports: &RouteExports,
    ) -> String {
        let pattern = &route.url_pattern;
        let only_page = exports.contains("page") && !exports.contains("get");
        let mut expr = if only_page {
            format!("::frosh::FsRoute::page({pattern:?}, {ident}::page)")
        } else {
            format!("::frosh::FsRoute::new({pattern:?})")
        };
        let mut calls = Vec::new();
        for name in ROUTE_EXPORTS.iter().filter(|name| exports.contains(name)) {
            match *name {
                "config" => calls.push(format!("with_config({ident}::config())")),
                "sitemap" => calls.push(format!("with_sitemap({ident}::sitemap)")),
                "page" if only_page => {}
                "page" => calls.push(format!("with_page({ident}::page)")),
                method => calls.push(format!("{method}({ident}::{method})")),
            }
        }
        if let Some(app) = &route.app_wrapper {
            calls.push(format!(
                "with_app_wrapper_export({})",
                self.conventions[app]
            ));
        }
        for layout in &route.layouts {
            calls.push(format!("with_layout_export({})", self.conventions[layout]));
        }
        for middleware in &route.middlewares {
            calls.push(format!(
                "with_middlewares({}())",
                self.conventions[middleware]
            ));
        }
        if let Some(error) = &route.error_handler {
            calls.push(format!("with_error_handler({})", self.conventions[error]));
        }
        for call in &calls {
            expr.push_str("\n            .");
            expr.push_str(call);
        }
        format!("    router = router.{register}(\n        {expr},\n    );\n")
    }
}

// [spec:frosh:req:routing.generated-format]
pub fn generate_routes_module(tree: &RouteTree, state_type: &str) -> io::Result<String> {
    let source = module_source(tree, state_type)?;
    let laid_out = formatted(&source, &tree.routes_root, &rustfmt::program());
    Ok(laid_out.unwrap_or(source))
}

// [spec:frosh:req:routing.generated-module+1]
// [spec:frosh:req:routing.auto-router-codegen]
// [spec:frosh:req:cli.generated-cfgs]
fn module_source(tree: &RouteTree, state_type: &str) -> io::Result<String> {
    let modules = RouteModules::read(tree)?;
    let hidden_exports_checks = &modules.hidden_exports_checks;
    let mut mod_decls = String::new();
    for (ident, rel) in &modules.declarations {
        mod_decls.push_str(&format!(
            "#[cfg(server)]\n#[path = {rel:?}]\npub mod {ident};\n"
        ));
    }

    let island_modules = declare_island_folders(&tree.routes_root)?;
    let manifest = generate_routes_manifest(tree);
    let routes = tree.routes.iter().zip(&modules.routes);
    let mut route_bindings: String = routes
        .map(|(route, (ident, exports))| modules.bind_route("route", route, ident, exports))
        .collect();
    let no_handlers = RouteExports::default();
    for directory in &tree.boundaries {
        route_bindings.push_str(&modules.bind_route("boundary", directory, "", &no_handlers));
    }
    let router_body = if route_bindings.is_empty() {
        "    ::frosh::FsRouter::default()\n".to_owned()
    } else {
        format!("    let mut router = ::frosh::FsRouter::default();\n{route_bindings}    router\n")
    };

    Ok(format!(
        "{GENERATED_ROUTES_HEADER} — do not edit manually.\n\
         // Regenerate with `frosh gen` (also run automatically by `frosh dev` and `frosh build`).\n\n\
         {mod_decls}{island_modules}{hidden_exports_checks}\n\
         {manifest}\n\
         #[cfg(server)]\n\
         pub fn build_fs_router() -> ::frosh::FsRouter<{state_type}> {{\n\
         {router_body}\
         }}\n"
    ))
}

// [spec:frosh:req:routing.generated-module+1]
pub fn write_routes_module(project_root: &Path) -> io::Result<Option<PathBuf>> {
    write_module(project_root, &rustfmt::program())
}

// [spec:frosh:req:routing.generated-module+1]
// [spec:frosh:req:routing.generated-format]
pub(crate) fn write_module(project_root: &Path, rustfmt: &OsStr) -> io::Result<Option<PathBuf>> {
    let tree = scan_routes(project_root)?;
    if !tree.routes_root.is_dir() {
        return Ok(None);
    }
    let state = detect_frosh_state_type(project_root)?.unwrap_or_else(|| "()".to_owned());
    let target = tree.routes_root.join("mod.rs");
    let existing = if target.is_file() {
        let existing = fs::read_to_string(&target)?;
        if !existing.starts_with(GENERATED_ROUTES_HEADER) {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                format!(
                    "refusing to overwrite hand-written `{}` (missing `{GENERATED_ROUTES_HEADER}` header)",
                    target.display()
                ),
            ));
        }
        Some(existing)
    } else if target.is_symlink() {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!(
                "refusing to write through `{}`, a link to something that is not a file",
                target.display()
            ),
        ));
    } else {
        None
    };
    let source = module_source(&tree, &state)?;
    let laid_out = formatted(&source, &tree.routes_root, rustfmt);
    let is_current = existing.is_some_and(|existing| match &laid_out {
        Some(module) => existing == *module,
        None => is_same_code(&existing, &source),
    });
    if !is_current {
        fs::write(&target, laid_out.unwrap_or(source))?;
    }
    Ok(Some(target))
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::{SystemTime, UNIX_EPOCH};

    use super::{
        ConventionKind, GENERATED_ROUTES_HEADER, ParsedSegment, Segment, detect_frosh_state_type,
        format_rerun_directives, generate_routes_manifest, generate_routes_module,
        parse_route_segment, scan_routes, write_routes_module,
    };

    static SEQ: AtomicUsize = AtomicUsize::new(0);

    fn generate(files: &[(&str, &str)]) -> Result<String, String> {
        let root = std::env::temp_dir().join(format!(
            "frosh_generate_{}_{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        let outcome = (|| -> std::io::Result<String> {
            for (path, source) in files {
                let file = root.join(path);
                fs::create_dir_all(file.parent().unwrap_or(&root))?;
                fs::write(file, source)?;
            }
            let manifest = "[package.metadata.frosh]\nstate = \"crate::State\"\n";
            fs::write(root.join("Cargo.toml"), manifest)?;
            write_routes_module(&root)?;
            fs::read_to_string(root.join("routes/mod.rs"))
        })();
        let _ = fs::remove_dir_all(&root);
        outcome.map_err(|err| err.to_string())
    }

    // [spec:frosh:req:routing.convention-exports/test]
    #[test]
    fn a_misnamed_convention_file_is_refused() -> Result<(), String> {
        struct Report {
            misnamed: Vec<(&'static str, Result<String, String>)>,
            helpers: Result<String, String>,
        }

        const MIDDLEWARE: &str = "pub fn middleware() {}";

        fn produce() -> Report {
            let files = [
                "routes/admin/_middlewares.rs",
                "routes/admin/_Middleware.rs",
                "routes/admin/_middleware/mod.rs",
                "routes/admin/middleware.rs",
                "routes/admin.rs",
            ];
            let misnamed = files.map(|file| (file, generate(&[(file, MIDDLEWARE)])));
            let helpers = generate(&[
                ("routes/_middleware.rs", MIDDLEWARE),
                ("routes/_middleware/session.rs", "pub fn session() {}"),
                ("routes/_helpers.rs", "pub fn middleware() {}"),
                ("routes/index.rs", "pub async fn page() {}"),
            ]);
            Report {
                misnamed: misnamed.into(),
                helpers,
            }
        }

        fn assert_report(Report { misnamed, helpers }: Report) -> Result<(), String> {
            for (file, outcome) in misnamed {
                let refusal = outcome.err().ok_or(format!("{file} was accepted"))?;
                if !refusal.contains("admin") || !refusal.contains("`_middleware") {
                    return Err(format!("expected the file and the right name: {refusal}"));
                }
            }
            if !helpers?.contains(".with_middlewares(_middleware::middleware())") {
                return Err("helpers beside `_middleware.rs` hid its middleware".to_owned());
            }
            Ok(())
        }

        assert_report(produce())
    }

    // [spec:frosh:req:routing.route-exports/test]
    #[test]
    fn an_ignored_route_file_is_refused() -> Result<(), String> {
        struct Report {
            refusals: Vec<(&'static str, Result<String, String>)>,
        }

        fn produce() -> Report {
            let page = "pub async fn page() {}";
            let route = |source| generate(&[("routes/blog.rs", source)]);
            let refusals = vec![
                ("nothing to serve", route("//! Marker.")),
                ("nothing to serve", route("pub fn config() {}")),
                ("nothing to serve", route("pub async fn sitemap() {}")),
                ("nothing to serve", route("pub use crate::posts::*;")),
                (
                    "`async fn get_all`",
                    route("pub async fn page() {} pub async fn get_all() {}"),
                ),
                (
                    "`fn options`",
                    route("pub async fn page() {} pub fn options() {}"),
                ),
                (
                    "`const CONFIG`",
                    route("pub async fn page() {} pub const CONFIG: RouteConfig = OFF;"),
                ),
                (
                    "`middleware`, which is only read from `_middleware.rs`",
                    route("pub async fn page() {} pub(crate) fn middleware() {}"),
                ),
                (
                    "`get`, which is only read from a route file",
                    generate(&[(
                        "routes/_layout.rs",
                        "pub fn layout() {} pub async fn get() {}",
                    )]),
                ),
                (
                    "answers the same URLs as",
                    generate(&[("routes/(a)/blog.rs", page), ("routes/blog/index.rs", page)]),
                ),
                (
                    "answers the same URLs as",
                    generate(&[("routes/[id].rs", page), ("routes/[slug].rs", page)]),
                ),
                (
                    "name it `index.rs`",
                    generate(&[("routes/blog/mod.rs", page)]),
                ),
            ];
            Report { refusals }
        }

        fn assert_report(Report { refusals }: Report) -> Result<(), String> {
            for (why, outcome) in refusals {
                let refusal = outcome.err().ok_or(format!("accepted: {why}"))?;
                if !refusal.contains(why) || !refusal.contains("frosh_generate_") {
                    return Err(format!("expected the file and {why:?}: {refusal}"));
                }
            }
            Ok(())
        }

        assert_report(produce())
    }

    // [spec:frosh:req:routing.generated-names/test]
    #[test]
    fn generated_names_are_valid_and_unique() -> Result<(), String> {
        struct Report {
            module: Result<String, String>,
            refusals: Vec<(&'static str, Result<String, String>)>,
        }

        fn produce() -> Report {
            let page = "pub async fn page() {}";
            let refused = |file, why| (why, generate(&[(file, page)]));
            Report {
                module: generate(&[
                    ("routes/docs/[slug].rs", page),
                    ("routes/docs/[...slug].rs", page),
                    ("routes/a/b/[type].rs", page),
                    ("routes/a_b/[[type]].rs", page),
                    ("routes/a-b/[type].rs", page),
                    ("routes/do.rs", page),
                    ("routes/str.rs", page),
                ]),
                refusals: vec![
                    refused("routes/[self].rs", "invalid parameter `[self]`"),
                    refused("routes/[_].rs", "invalid parameter `[_]`"),
                    refused("routes/[a-b].rs", "invalid parameter `[a-b]`"),
                    refused("routes/[id]/[id].rs", "`id` twice"),
                    refused("routes/:id.rs", "write `[name]`"),
                ],
            }
        }

        fn assert_report(Report { module, refusals }: Report) -> Result<(), String> {
            let module = module?;
            let expected = [
                "pub struct RoutesDocsSlugParams {",
                "pub struct RoutesDocsSlugAllParams {",
                "pub struct RoutesABTypeParams {",
                "pub struct RoutesABTypeOptParams {",
                "pub struct RoutesABType2Params {",
                "pub r#type: String,",
                "pub r#type: Option<String>,",
                "r#type: map.get(\"type\").cloned(),",
                "pub mod _do;",
                "pub mod _str;",
            ];
            if let Some(name) = expected
                .iter()
                .find(|name| module.matches(**name).count() == 0)
            {
                return Err(format!("expected {name} in {module}"));
            }
            for (why, outcome) in refusals {
                let refusal = outcome.err().ok_or(format!("accepted: {why}"))?;
                if !refusal.contains(why) || !refusal.contains("frosh_generate_") {
                    return Err(format!("expected the file and {why:?}: {refusal}"));
                }
            }
            Ok(())
        }

        assert_report(produce())
    }

    // [spec:frosh:req:routing.route-exports/test]
    #[test]
    fn every_route_export_is_wired() -> Result<(), String> {
        struct Report {
            module: Result<String, String>,
        }

        fn produce() -> Report {
            let blog = "pub use crate::posts::{config, head};\n\
                        pub async fn page() {}\n\
                        pub(crate) async fn patch() {}\n\
                        pub(crate) async fn load() {}\n\
                        pub async fn sitemap() {}\n\
                        pub fn slug() {}\n\
                        async fn draft() {}\n";
            Report {
                module: generate(&[
                    ("routes/blog.rs", blog),
                    ("routes/mod/index.rs", "pub async fn get() {}"),
                ]),
            }
        }

        fn assert_report(Report { module }: Report) -> Result<(), String> {
            let module = module?;
            let blog = "\n        ::frosh::FsRoute::page(\"/blog\", blog::page)\
                        \n            .with_config(blog::config())\
                        \n            .head(blog::head)\
                        \n            .patch(blog::patch)\
                        \n            .with_sitemap(blog::sitemap),\n";
            if !module.contains(blog) {
                return Err(format!("expected {blog} in {module}"));
            }
            if !module.contains("::frosh::FsRoute::new(\"/mod\")") {
                return Err(format!(
                    "a directory named `mod` is part of the URL: {module}"
                ));
            }
            Ok(())
        }

        assert_report(produce())
    }

    // [spec:frosh:syn:routing.file-conventions/test]
    #[test]
    fn route_segment_corpus_covers_all_productions_and_errors() {
        let valid: &[(&str, ParsedSegment)] = &[
            ("index", ParsedSegment::Index),
            (
                "about",
                ParsedSegment::Segment(Segment::Static("about".into())),
            ),
            (
                "[slug]",
                ParsedSegment::Segment(Segment::Dynamic("slug".into())),
            ),
            (
                "[...path]",
                ParsedSegment::Segment(Segment::CatchAll("path".into())),
            ),
            ("(marketing)", ParsedSegment::Group("marketing".into())),
            ("_app", ParsedSegment::Convention(ConventionKind::App)),
            ("_layout", ParsedSegment::Convention(ConventionKind::Layout)),
            (
                "_middleware",
                ParsedSegment::Convention(ConventionKind::Middleware),
            ),
            ("_error", ParsedSegment::Convention(ConventionKind::Error)),
            ("_islands", ParsedSegment::Ignored),
            ("_helper", ParsedSegment::Ignored),
        ];
        for (input, expected) in valid {
            assert_eq!(parse_route_segment(input).unwrap(), *expected, "{input}");
        }

        let invalid = [
            "",
            "[]",
            "[...]",
            "[1bad]",
            "[a-b]",
            "[unclosed",
            "()",
            "(a(b))",
            "(unclosed",
        ];
        for bad in invalid {
            assert!(parse_route_segment(bad).is_err(), "expected err for {bad}");
        }
    }

    // [spec:frosh:req:routing.codegen-determinism/test]
    #[test]
    fn scan_routes_is_deterministic_and_emits_rerun_directives() {
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("frosh-routes-test-{unique}"));
        fs::create_dir_all(dir.join("src/routes/(marketing)")).unwrap();
        fs::create_dir_all(dir.join("src/routes/blog/_islands")).unwrap();

        for (rel, body) in [
            ("src/routes/_app.rs", "// app"),
            ("src/routes/_layout.rs", "// root layout"),
            ("src/routes/_middleware.rs", "// root mw"),
            ("src/routes/_error.rs", "// root err"),
            ("src/routes/index.rs", "// home"),
            ("src/routes/(marketing)/_layout.rs", "// group layout"),
            ("src/routes/(marketing)/about.rs", "// about"),
            ("src/routes/blog/_middleware.rs", "// blog mw"),
            ("src/routes/blog/_islands/Like.rs", "// ignored island"),
            ("src/routes/blog/featured.rs", "// static"),
            ("src/routes/blog/[slug].rs", "// dynamic"),
            ("src/routes/blog/[...rest].rs", "// catchall"),
        ] {
            fs::write(dir.join(rel), body).unwrap();
        }

        let first = scan_routes(&dir).unwrap();
        let second = scan_routes(&dir).unwrap();
        assert_eq!(first, second);

        let urls: Vec<&str> = first
            .routes
            .iter()
            .map(|r| r.url_pattern.as_str())
            .collect();
        assert_eq!(
            urls,
            vec![
                "/",
                "/about",
                "/blog/featured",
                "/blog/:slug",
                "/blog/*rest"
            ]
        );

        let about = first
            .routes
            .iter()
            .find(|r| r.url_pattern == "/about")
            .unwrap();
        assert_eq!(about.app_wrapper.as_deref(), Some("routes::_app"));
        assert_eq!(
            about.layouts,
            vec!["routes::_layout", "routes::(marketing)::_layout"]
        );
        assert_eq!(about.middlewares, vec!["routes::_middleware"]);

        let slug = first
            .routes
            .iter()
            .find(|r| r.url_pattern == "/blog/:slug")
            .unwrap();
        assert_eq!(slug.param_names, vec!["slug"]);
        assert_eq!(
            slug.middlewares,
            vec!["routes::_middleware", "routes::blog::_middleware"]
        );

        let reruns = format_rerun_directives(&first);
        assert!(
            reruns
                .iter()
                .any(|l| l.starts_with("cargo:rerun-if-changed="))
        );

        let m1 = generate_routes_manifest(&first);
        let m2 = generate_routes_manifest(&second);
        assert_eq!(m1, m2);
        assert!(m1.contains("url_pattern: \"/blog/:slug\""));
        assert!(m1.contains("pub struct RoutesBlogSlugParams"));
        assert!(m1.contains("pub slug: String"));
        assert!(m1.contains("pub struct RoutesBlogRestParams"));
        assert!(m1.contains("pub rest: String"));

        let _ = fs::remove_dir_all(&dir);
    }

    // [spec:frosh:req:routing.auto-router-codegen/test]
    // [spec:frosh:req:cli.generated-cfgs/test]
    #[test]
    fn generated_router_wires_conventions_and_handlers() -> Result<(), String> {
        struct Report {
            module: Result<String, String>,
        }

        fn produce() -> Report {
            Report {
                module: generate(&[
                    ("routes/_app.rs", "pub fn app_wrapper() {}"),
                    ("routes/_layout.rs", "pub fn layout() {}"),
                    ("routes/_middleware.rs", "pub fn middleware() {}"),
                    ("routes/_error.rs", "pub async fn error() {}"),
                    (
                        "routes/blog/[slug].rs",
                        "pub async fn get() {}\npub async fn post() {}",
                    ),
                    ("routes/(marketing)/about.rs", "pub async fn page() {}"),
                ]),
            }
        }

        fn assert_report(Report { module }: Report) -> Result<(), String> {
            let module = module?;
            let expected = [
                "#[cfg(server)]\npub fn build_fs_router() -> ::frosh::FsRouter<crate::State>",
                "::frosh::FsRoute::new(\"/blog/:slug\")",
                ".get(blog_slug::get)",
                ".post(blog_slug::post)",
                "::frosh::FsRoute::page(\"/about\", marketing_about::page)",
                ".with_app_wrapper_export(_app::app_wrapper)",
                ".with_layout_export(_layout::layout)",
                ".with_middlewares(_middleware::middleware())",
                ".with_error_handler(_error::error)",
            ];
            match expected.iter().find(|wiring| !module.contains(**wiring)) {
                Some(missing) => Err(format!("expected {missing} in {module}")),
                None if module.contains("target_arch") => Err("gated on target_arch".to_owned()),
                None => Ok(()),
            }
        }

        assert_report(produce())
    }

    // [spec:frosh:req:routing.unmatched-errors/test]
    #[test]
    fn directories_bind_boundaries_for_unmatched_urls() -> Result<(), String> {
        struct Report {
            module: Result<String, String>,
        }

        fn produce() -> Report {
            const PAGE: &str = "pub async fn page() {}";
            const ERROR: &str = "pub async fn error() {}";
            Report {
                module: generate(&[
                    ("routes/_error.rs", ERROR),
                    ("routes/about.rs", PAGE),
                    ("routes/plain/deeper/page.rs", PAGE),
                    ("routes/docs/_middleware.rs", "pub fn middleware() {}"),
                    ("routes/docs/[...path].rs", PAGE),
                    ("routes/[lang]/blog/_error.rs", ERROR),
                    ("routes/[lang]/blog/[slug].rs", PAGE),
                    ("routes/(shop)/_error.rs", ERROR),
                    ("routes/(shop)/cart.rs", PAGE),
                    ("routes/(shop)/orders/[id].rs", PAGE),
                ]),
            }
        }

        fn assert_report(Report { module }: Report) -> Result<(), String> {
            let module: String = module?.split_whitespace().collect();
            let module = module.replace(",)", ")");
            let bindings: Vec<&str> = module
                .split("router=router.")
                .filter_map(|binding| binding.strip_prefix("boundary("))
                .map(|binding| binding.split(';').next().unwrap_or_default())
                .collect();
            let expected = [
                "::frosh::FsRoute::new(\"/\").with_error_handler(_error::error))",
                "::frosh::FsRoute::new(\"/orders\").with_error_handler(shop_error::error))",
                "::frosh::FsRoute::new(\"/:lang/blog\").with_error_handler(lang_blog_error::error))",
                "::frosh::FsRoute::new(\"/docs\")\
                 .with_middlewares(docs_middleware::middleware())\
                 .with_error_handler(_error::error))",
            ];
            if bindings != expected {
                return Err(format!("expected {expected:#?}, got {bindings:#?}"));
            }
            Ok(())
        }

        assert_report(produce())
    }

    // [spec:frosh:req:routing.optional-segments/test]
    #[test]
    fn optional_route_segments_scan_and_generate_option_params() {
        assert_eq!(
            parse_route_segment("[[lang]]").unwrap(),
            ParsedSegment::Segment(Segment::Optional("lang".into()))
        );
        assert!(parse_route_segment("[[]]").is_err());
        assert!(parse_route_segment("[[...rest]]").is_err());
        assert!(parse_route_segment("[[lang]").is_err());

        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("frosh-optional-routes-{unique}"));
        fs::create_dir_all(dir.join("routes/[[lang]]/resource")).unwrap();
        fs::create_dir_all(dir.join("routes/[[lang]]/doc")).unwrap();
        fs::create_dir_all(dir.join("routes/api")).unwrap();

        fs::write(
            dir.join("routes/[[lang]]/_layout.rs"),
            "pub fn layout() {}\n",
        )
        .unwrap();
        fs::write(
            dir.join("routes/[[lang]]/index.rs"),
            "pub async fn page() {}\n",
        )
        .unwrap();
        fs::write(
            dir.join("routes/[[lang]]/about.rs"),
            "pub async fn page() {}\n",
        )
        .unwrap();
        fs::write(
            dir.join("routes/[[lang]]/resource/[id].rs"),
            "pub async fn page() {}\n",
        )
        .unwrap();
        fs::write(
            dir.join("routes/[[lang]]/doc/[...slug].rs"),
            "pub async fn page() {}\n",
        )
        .unwrap();
        fs::write(dir.join("routes/api/search.rs"), "pub async fn get() {}\n").unwrap();

        let tree = scan_routes(&dir).unwrap();
        let patterns: Vec<&str> = tree.routes.iter().map(|r| r.url_pattern.as_str()).collect();
        assert_eq!(
            patterns,
            vec![
                "/api/search",
                "/:lang?",
                "/:lang?/about",
                "/:lang?/doc/*slug",
                "/:lang?/resource/:id",
            ]
        );

        let manifest = generate_routes_manifest(&tree);
        assert!(manifest.contains("pub lang: Option<String>"));
        assert!(manifest.contains("pub id: String"));
        assert!(manifest.contains("pub slug: String"));
        assert!(manifest.contains("lang: map.get(\"lang\").cloned(),"));

        let _ = fs::remove_dir_all(&dir);
    }

    // [spec:frosh:req:ssr.context-layouts/test]
    #[test]
    fn codegen_wires_rsx_layouts_and_page_pairing() {
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("frosh-rsx-layouts-{unique}"));
        fs::create_dir_all(dir.join("routes/[[lang]]")).unwrap();

        fs::write(
            dir.join("routes/_app.rs"),
            "pub fn app_wrapper(ctx: &Context<State>, children: Element) -> Element { children }\n",
        )
        .unwrap();
        fs::write(
            dir.join("routes/[[lang]]/_layout.rs"),
            "pub fn layout(ctx: &Context<State>, children: Element) -> Element { children }\n",
        )
        .unwrap();
        fs::write(
            dir.join("routes/[[lang]]/index.rs"),
            "pub async fn get(ctx: Context<State>) -> RouteResult { ctx.page().await }\npub async fn page(ctx: Context<State>) -> Element { todo!() }\n",
        )
        .unwrap();

        let tree = scan_routes(&dir).unwrap();
        let code = generate_routes_module(&tree, "crate::State").unwrap();

        assert!(code.contains(".with_page(lang_opt_index::page)"));
        assert!(code.contains(".get(lang_opt_index::get)"));
        assert!(code.contains(".with_app_wrapper_export(_app::app_wrapper)"));
        assert!(code.contains(".with_layout_export(lang_opt_layout::layout)"));

        let _ = fs::remove_dir_all(&dir);
    }

    // [spec:frosh:req:routing.generated-module+1/test]
    // [spec:frosh:req:cli.generated-cfgs/test]
    #[test]
    fn generated_routes_module_uses_relative_paths() {
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("frosh-gen-mod-{unique}"));
        fs::create_dir_all(dir.join("src/routes/[[lang]]/resource")).unwrap();
        fs::create_dir_all(dir.join("src/routes/[[lang]]/doc")).unwrap();
        fs::create_dir_all(dir.join("src/routes/api")).unwrap();

        fs::write(
            dir.join("Cargo.toml"),
            "[package]\nname = \"demo\"\nversion = \"0.1.0\"\n\n[package.metadata.frosh]\nstate = \"crate::state::AppState\"\n",
        )
        .unwrap();
        fs::write(
            dir.join("src/routes/_app.rs"),
            "pub fn app_wrapper(ctx: &Context<S>, c: Element) -> Element { c }\n",
        )
        .unwrap();
        fs::write(
            dir.join("src/routes/[[lang]]/_layout.rs"),
            "pub fn layout(ctx: &Context<S>, c: Element) -> Element { c }\n",
        )
        .unwrap();
        fs::write(
            dir.join("src/routes/[[lang]]/resource/[id].rs"),
            "pub async fn get() {}\npub async fn page() {}\n",
        )
        .unwrap();
        fs::write(
            dir.join("src/routes/[[lang]]/doc/[...slug].rs"),
            "pub async fn page() {}\n",
        )
        .unwrap();
        fs::write(
            dir.join("src/routes/api/search.rs"),
            "pub async fn get() {}\n",
        )
        .unwrap();

        assert_eq!(
            detect_frosh_state_type(&dir).unwrap().as_deref(),
            Some("crate::state::AppState")
        );

        let written = write_routes_module(&dir).unwrap().unwrap();
        assert_eq!(written, dir.join("src/routes/mod.rs"));
        let code = fs::read_to_string(&written).unwrap();

        assert!(code.starts_with(GENERATED_ROUTES_HEADER));
        assert!(code.contains("#[path = \"_app.rs\"]\npub mod _app;"));
        assert!(code.contains("#[path = \"[[lang]]/_layout.rs\"]\npub mod lang_opt_layout;"));
        assert!(
            code.contains("#[path = \"[[lang]]/resource/[id].rs\"]\npub mod lang_opt_resource_id;")
        );
        assert!(
            code.contains(
                "#[path = \"[[lang]]/doc/[...slug].rs\"]\npub mod lang_opt_doc_slug_all;"
            )
        );
        assert!(code.contains("#[path = \"api/search.rs\"]\npub mod api_search;"));
        assert!(
            code.contains("pub fn build_fs_router() -> ::frosh::FsRouter<crate::state::AppState>")
        );
        assert!(code.contains("pub const ROUTE_MANIFEST: &[RouteManifestEntry]"));
        assert!(code.contains("#[cfg(server)]\n#[path = \"_app.rs\"]\npub mod _app;"));
        assert!(code.contains("#[cfg(server)]\npub fn build_fs_router()"));
        assert!(code.contains("#[cfg(server)]\nimpl ::frosh::FromParams for "));
        assert!(!code.contains("target_arch"));
        assert!(!code.contains(&dir.to_string_lossy().into_owned()));

        let tree = scan_routes(&dir).unwrap();
        let regenerated = generate_routes_module(&tree, "crate::state::AppState").unwrap();
        assert_eq!(code, regenerated);
        assert_eq!(write_routes_module(&dir).unwrap(), Some(written.clone()));

        fs::write(&written, "// hand-written routes module\n").unwrap();
        assert!(write_routes_module(&dir).is_err());

        let _ = fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn routes_module_is_not_written_through_a_link() -> Result<(), String> {
        struct Report {
            refused: bool,
            wrote_outside: bool,
        }

        fn produce() -> Report {
            let dir =
                std::env::temp_dir().join(format!("frosh_routes_link_{}", std::process::id()));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(dir.join("src/routes")).unwrap();
            fs::write(dir.join("src/routes/index.rs"), "pub async fn page() {}\n").unwrap();
            let outside = dir.join("outside.rs");
            std::os::unix::fs::symlink(&outside, dir.join("src/routes/mod.rs")).unwrap();
            let refused = write_routes_module(&dir).is_err();
            let wrote_outside = outside.exists();
            let _ = fs::remove_dir_all(&dir);
            Report {
                refused,
                wrote_outside,
            }
        }

        fn assert_report(
            Report {
                refused,
                wrote_outside,
            }: Report,
        ) -> Result<(), String> {
            if wrote_outside {
                return Err("the routes module was written through a dangling link".to_owned());
            }
            if !refused {
                return Err("nothing was written, but no error says so".to_owned());
            }
            Ok(())
        }

        assert_report(produce())
    }
}
