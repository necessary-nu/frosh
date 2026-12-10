use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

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
    pub rerun_paths: Vec<PathBuf>,
    pub convention_files: BTreeMap<String, PathBuf>,
}

// [spec:frosh:syn:routing.file-conventions]
pub fn parse_route_segment(stem: &str) -> Result<ParsedSegment, String> {
    if stem.is_empty() {
        return Err("empty route segment".to_owned());
    }
    match stem {
        "index" => return Ok(ParsedSegment::Index),
        "_app" => return Ok(ParsedSegment::Convention(ConventionKind::App)),
        "_layout" => return Ok(ParsedSegment::Convention(ConventionKind::Layout)),
        "_middleware" => return Ok(ParsedSegment::Convention(ConventionKind::Middleware)),
        "_error" => return Ok(ParsedSegment::Convention(ConventionKind::Error)),
        "_islands" | "mod" => return Ok(ParsedSegment::Ignored),
        _ => {}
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
            return Err(format!("invalid optional parameter `{stem}`"));
        }
        return Ok(ParsedSegment::Segment(Segment::Optional(inner.to_owned())));
    }

    if let Some(inner) = stem.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
        if let Some(rest) = inner.strip_prefix("...") {
            if !is_valid_param_name(rest) {
                return Err(format!("invalid catch-all parameter `{stem}`"));
            }
            return Ok(ParsedSegment::Segment(Segment::CatchAll(rest.to_owned())));
        }
        if !is_valid_param_name(inner) {
            return Err(format!("invalid dynamic parameter `{stem}`"));
        }
        return Ok(ParsedSegment::Segment(Segment::Dynamic(inner.to_owned())));
    }
    if stem.contains('[') || stem.contains(']') {
        return Err(format!("unbalanced bracket in `{stem}`"));
    }

    if stem.starts_with('_') {
        return Ok(ParsedSegment::Ignored);
    }

    Ok(ParsedSegment::Segment(Segment::Static(stem.to_owned())))
}

fn is_valid_param_name(name: &str) -> bool {
    !name.is_empty()
        && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
        && !name.starts_with(|c: char| c.is_ascii_digit())
}

#[derive(Clone, Default)]
struct ScopeContext {
    segments: Vec<Segment>,
    app_wrapper: Option<String>,
    layouts: Vec<String>,
    middlewares: Vec<String>,
    error_handler: Option<String>,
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
        if path.extension().and_then(|e| e.to_str()) != Some("rs") {
            continue;
        }
        tree.rerun_paths.push(path.clone());
        let stem = path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or_default();
        let parsed = parse_route_segment(stem)
            .map_err(|msg| io::Error::new(io::ErrorKind::InvalidData, msg))?;
        let module_path = file_to_module(project_root, &path);

        match parsed {
            ParsedSegment::Convention(ConventionKind::App) => {
                tree.convention_files
                    .insert(module_path.clone(), path.clone());
                scope.app_wrapper = Some(module_path);
            }
            ParsedSegment::Convention(ConventionKind::Layout) => {
                tree.convention_files
                    .insert(module_path.clone(), path.clone());
                scope.layouts.push(module_path);
            }
            ParsedSegment::Convention(ConventionKind::Middleware) => {
                tree.convention_files
                    .insert(module_path.clone(), path.clone());
                scope.middlewares.push(module_path);
            }
            ParsedSegment::Convention(ConventionKind::Error) => {
                tree.convention_files
                    .insert(module_path.clone(), path.clone());
                scope.error_handler = Some(module_path);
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
        let param_names: Vec<String> = segments
            .iter()
            .filter_map(|s| match s {
                Segment::Dynamic(n) | Segment::Optional(n) | Segment::CatchAll(n) => {
                    Some(n.clone())
                }
                Segment::Static(_) => None,
            })
            .collect();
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

    for subdir in subdirs {
        let name = subdir
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or_default();
        let parsed = parse_route_segment(name)
            .map_err(|msg| io::Error::new(io::ErrorKind::InvalidData, msg))?;
        match parsed {
            ParsedSegment::Ignored | ParsedSegment::Convention(_) => continue,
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

// [spec:frosh:req:routing.codegen-determinism]
pub fn scan_routes(project_root: &Path) -> io::Result<RouteTree> {
    let routes_root = if project_root.join("src/routes").is_dir() {
        project_root.join("src/routes")
    } else {
        project_root.join("routes")
    };

    let mut tree = RouteTree {
        routes_root: routes_root.clone(),
        ..RouteTree::default()
    };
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

fn route_struct_name(module_path: &str) -> String {
    let mut name = String::new();
    for segment in module_path.split("::") {
        let cleaned = segment.trim_matches(|c: char| matches!(c, '(' | ')' | '[' | ']' | '.'));
        for part in cleaned.split(|c: char| !c.is_ascii_alphanumeric()) {
            let mut chars = part.chars();
            if let Some(first) = chars.next() {
                name.push(first.to_ascii_uppercase());
                name.extend(chars);
            }
        }
    }
    if name.is_empty() {
        name.push_str("Root");
    }
    name.push_str("Params");
    name
}

// [spec:frosh:req:routing.typed-params]
// [spec:frosh:req:routing.optional-segments]
// [spec:frosh:req:cli.generated-cfgs]
pub fn generate_typed_params(tree: &RouteTree) -> String {
    let mut out = String::new();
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
        let struct_name = route_struct_name(&r.module_path);
        out.push_str(&format!(
            "#[derive(Clone, Debug, PartialEq, Eq)]\npub struct {struct_name} {{\n"
        ));
        for p in &r.param_names {
            if optional_params.contains(p.as_str()) {
                out.push_str(&format!("    pub {p}: Option<String>,\n"));
            } else {
                out.push_str(&format!("    pub {p}: String,\n"));
            }
        }
        out.push_str("}\n\n");
        out.push_str(&format!(
            "impl {struct_name} {{\n    pub fn from_map(map: &::std::collections::HashMap<String, String>) -> Result<Self, String> {{\n        Ok(Self {{\n"
        ));
        for p in &r.param_names {
            if optional_params.contains(p.as_str()) {
                out.push_str(&format!("            {p}: map.get({p:?}).cloned(),\n"));
            } else {
                out.push_str(&format!(
                    "            {p}: map\n                .get({p:?})\n                .cloned()\n                .ok_or_else(|| \"missing param `{p}`\".to_owned())?,\n"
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
        "#[derive(Clone, Copy, Debug, PartialEq, Eq)]\npub struct RouteManifestEntry {\n    pub url_pattern: &'static str,\n    pub module_path: &'static str,\n    pub params: &'static [&'static str],\n    pub app_wrapper: Option<&'static str>,\n    pub layouts: &'static [&'static str],\n    pub middlewares: &'static [&'static str],\n    pub error_handler: Option<&'static str>,\n}\n\npub const ROUTE_MANIFEST: &[RouteManifestEntry] = &[\n",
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

fn scan_pub_fns(source: &str) -> BTreeMap<String, usize> {
    let mut found = BTreeMap::new();
    let bytes = source.as_bytes();
    let mut pos = 0;
    while pos < bytes.len() {
        let rest = &source[pos..];
        let trimmed_offset = rest.len() - rest.trim_start().len();
        let line_start = pos + trimmed_offset;
        let line_end = source[line_start..]
            .find('\n')
            .map(|o| line_start + o)
            .unwrap_or(bytes.len());
        let line = &source[line_start..line_end];

        let after_kw = line
            .strip_prefix("pub async fn ")
            .map(|s| line_start + "pub async fn ".len() + (s.len() - s.trim_start().len()))
            .or_else(|| {
                line.strip_prefix("pub fn ")
                    .map(|s| line_start + "pub fn ".len() + (s.len() - s.trim_start().len()))
            });

        if let Some(name_start) = after_kw {
            let name: String = source[name_start..]
                .chars()
                .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
                .collect();
            if !name.is_empty() {
                let arity = count_fn_params(&source[name_start + name.len()..]);
                found.insert(name, arity);
            }
        }
        pos = (line_end + 1).min(bytes.len());
    }
    found
}

fn count_fn_params(after_name: &str) -> usize {
    let mut depth_angle = 0usize;
    let mut start_paren = None;
    for (idx, ch) in after_name.char_indices() {
        match ch {
            '<' => depth_angle += 1,
            '>' => depth_angle = depth_angle.saturating_sub(1),
            '(' if depth_angle == 0 => {
                start_paren = Some(idx + 1);
                break;
            }
            '{' | ';' if depth_angle == 0 => return 0,
            _ => {}
        }
    }
    let Some(start) = start_paren else {
        return 0;
    };
    let mut depth = 0usize;
    let mut commas = 0usize;
    let mut has_non_ws = false;
    let mut last_was_comma = false;
    for ch in after_name[start..].chars() {
        match ch {
            '(' | '[' | '{' | '<' => {
                depth += 1;
                has_non_ws = true;
                last_was_comma = false;
            }
            ')' if depth == 0 => break,
            ')' | ']' | '}' | '>' => {
                depth = depth.saturating_sub(1);
                last_was_comma = false;
            }
            ',' if depth == 0 => {
                commas += 1;
                last_was_comma = true;
            }
            c if !c.is_whitespace() => {
                has_non_ws = true;
                last_was_comma = false;
            }
            _ => {}
        }
    }
    if !has_non_ws {
        0
    } else if last_was_comma {
        commas
    } else {
        commas + 1
    }
}

pub const GENERATED_ROUTES_HEADER: &str = "// @generated by frosh";

fn escape_path_lit(path: &Path) -> String {
    let canonical = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    canonical
        .to_string_lossy()
        .replace('\\', "\\\\")
        .replace('"', "\\\"")
}

fn relative_path_lit(routes_root: &Path, file_path: &Path) -> io::Result<String> {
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
    let unix_rel = rel.to_string_lossy().replace('\\', "/");
    Ok(unix_rel.replace('"', "\\\""))
}

fn is_rust_keyword(ident: &str) -> bool {
    matches!(
        ident,
        "as" | "async"
            | "await"
            | "break"
            | "const"
            | "continue"
            | "crate"
            | "dyn"
            | "else"
            | "enum"
            | "extern"
            | "false"
            | "fn"
            | "for"
            | "gen"
            | "if"
            | "impl"
            | "in"
            | "let"
            | "loop"
            | "match"
            | "mod"
            | "move"
            | "mut"
            | "pub"
            | "ref"
            | "return"
            | "self"
            | "Self"
            | "static"
            | "struct"
            | "super"
            | "trait"
            | "true"
            | "try"
            | "type"
            | "unsafe"
            | "use"
            | "where"
            | "while"
    )
}

fn route_mod_ident(rel_path: &str, used: &mut BTreeSet<String>) -> String {
    let without_ext = rel_path.strip_suffix(".rs").unwrap_or(rel_path);
    let mut parts = Vec::new();
    for raw in without_ext.split('/') {
        let piece = if let Some(inner) = raw.strip_prefix("[[").and_then(|s| s.strip_suffix("]]")) {
            format!("{inner}_opt")
        } else if let Some(inner) = raw.strip_prefix("[...").and_then(|s| s.strip_suffix(']')) {
            format!("{inner}_all")
        } else if let Some(inner) = raw.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
            inner.to_owned()
        } else if let Some(inner) = raw.strip_prefix('(').and_then(|s| s.strip_suffix(')')) {
            inner.to_owned()
        } else {
            raw.to_owned()
        };
        let sanitized: String = piece
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || c == '_' {
                    c.to_ascii_lowercase()
                } else {
                    '_'
                }
            })
            .collect();
        let trimmed = if parts.is_empty() {
            sanitized.trim_end_matches('_')
        } else {
            sanitized.trim_matches('_')
        };
        if !trimmed.is_empty() {
            parts.push(trimmed.to_owned());
        }
    }
    let joined = parts.join("_");
    let mut base = String::with_capacity(joined.len());
    let mut prev_underscore = false;
    for ch in joined.chars() {
        if ch == '_' {
            if !prev_underscore {
                base.push(ch);
            }
            prev_underscore = true;
        } else {
            base.push(ch);
            prev_underscore = false;
        }
    }
    if base.is_empty() || base.starts_with(|c: char| c.is_ascii_digit()) || is_rust_keyword(&base) {
        base.insert(0, '_');
    }
    let mut candidate = base.clone();
    let mut suffix = 2usize;
    while !used.insert(candidate.clone()) {
        candidate = format!("{base}_{suffix}");
        suffix += 1;
    }
    candidate
}

// [spec:frosh:req:routing.generated-module]
pub fn detect_frosh_state_type(project_root: &Path) -> io::Result<Option<String>> {
    let manifest_path = project_root.join("Cargo.toml");
    let contents = match fs::read_to_string(&manifest_path) {
        Ok(text) => text,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(err),
    };
    let mut in_frosh_meta = false;
    for raw_line in contents.lines() {
        let line = raw_line.split('#').next().unwrap_or("").trim();
        if line.is_empty() {
            continue;
        }
        if line.starts_with('[') {
            in_frosh_meta = line == "[package.metadata.frosh]";
            continue;
        }
        if in_frosh_meta
            && let Some((k, v)) = line.split_once('=')
            && k.trim() == "state"
        {
            let val = v.trim().trim_matches('"').trim_matches('\'');
            if !val.is_empty() {
                return Ok(Some(val.to_owned()));
            }
        }
    }
    Ok(None)
}

fn build_route_bindings(
    tree: &RouteTree,
    conv_mod_names: &BTreeMap<String, (String, BTreeMap<String, usize>)>,
    route_mod_names: &BTreeMap<usize, (String, BTreeMap<String, usize>)>,
    mod_prefix: &str,
) -> String {
    let mut route_bindings = String::new();
    for (idx, route) in tree.routes.iter().enumerate() {
        let Some((ident, fns)) = route_mod_names.get(&idx) else {
            continue;
        };
        let has_page = fns.contains_key("page");
        let mut expr = if has_page && !fns.contains_key("get") {
            format!(
                "::frosh::FsRoute::page({:?}, {mod_prefix}{ident}::page)",
                route.url_pattern
            )
        } else {
            let mut base = format!("::frosh::FsRoute::new({:?})", route.url_pattern);
            if has_page {
                base.push_str(&format!(
                    "\n            .with_page({mod_prefix}{ident}::page)"
                ));
            }
            base
        };

        for method in ["get", "post", "put", "delete"] {
            if fns.contains_key(method) {
                expr.push_str(&format!(
                    "\n            .{method}({mod_prefix}{ident}::{method})"
                ));
            }
        }

        if let Some(ref app_key) = route.app_wrapper
            && let Some((cmod, cfns)) = conv_mod_names.get(app_key)
            && let Some(&arity) = cfns.get("app_wrapper")
        {
            if arity >= 2 {
                expr.push_str(&format!(
                    "\n            .with_rsx_app_wrapper({mod_prefix}{cmod}::app_wrapper)"
                ));
            } else {
                expr.push_str(&format!(
                    "\n            .with_app_wrapper({mod_prefix}{cmod}::app_wrapper)"
                ));
            }
        }

        for layout_key in &route.layouts {
            if let Some((cmod, cfns)) = conv_mod_names.get(layout_key)
                && let Some(&arity) = cfns.get("layout")
            {
                if arity >= 2 {
                    expr.push_str(&format!(
                        "\n            .with_rsx_layout({mod_prefix}{cmod}::layout)"
                    ));
                } else {
                    expr.push_str(&format!(
                        "\n            .with_layout({mod_prefix}{cmod}::layout)"
                    ));
                }
            }
        }

        for mw_key in &route.middlewares {
            if let Some((cmod, cfns)) = conv_mod_names.get(mw_key)
                && cfns.contains_key("middleware")
            {
                expr.push_str(&format!(
                    "\n            .with_middlewares({mod_prefix}{cmod}::middleware())"
                ));
            }
        }

        if let Some(ref err_key) = route.error_handler
            && let Some((cmod, cfns)) = conv_mod_names.get(err_key)
            && cfns.contains_key("error")
        {
            expr.push_str(&format!(
                "\n            .with_error_handler({mod_prefix}{cmod}::error)"
            ));
        }

        if !expr.contains('\n') && expr.len() <= 70 {
            route_bindings.push_str(&format!("    router = router.route({expr});\n"));
        } else {
            route_bindings.push_str(&format!(
                "    router = router.route(\n        {expr},\n    );\n"
            ));
        }
    }
    route_bindings
}

// [spec:frosh:req:routing.generated-module]
// [spec:frosh:req:routing.auto-router-codegen]
// [spec:frosh:req:ssr.context-layouts]
// [spec:frosh:req:cli.generated-cfgs]
pub fn generate_routes_module(tree: &RouteTree, state_type: &str) -> io::Result<String> {
    let mut used = BTreeSet::new();
    let mut conv_mod_names: BTreeMap<String, (String, BTreeMap<String, usize>)> = BTreeMap::new();
    let mut route_mod_names: BTreeMap<usize, (String, BTreeMap<String, usize>)> = BTreeMap::new();
    let mut sorted_mods: BTreeMap<String, String> = BTreeMap::new();

    for (mod_path, file_path) in &tree.convention_files {
        let src = fs::read_to_string(file_path)?;
        let fns = scan_pub_fns(&src);
        let rel = relative_path_lit(&tree.routes_root, file_path)?;
        let ident = route_mod_ident(&rel, &mut used);
        sorted_mods.insert(ident.clone(), rel);
        conv_mod_names.insert(mod_path.clone(), (ident, fns));
    }

    for (idx, route) in tree.routes.iter().enumerate() {
        let src = fs::read_to_string(&route.source_file)?;
        let fns = scan_pub_fns(&src);
        let has_methods = ["get", "post", "put", "delete"]
            .iter()
            .any(|m| fns.contains_key(*m));
        let has_page = fns.contains_key("page");
        if !has_methods && !has_page {
            continue;
        }
        let rel = relative_path_lit(&tree.routes_root, &route.source_file)?;
        let ident = route_mod_ident(&rel, &mut used);
        sorted_mods.insert(ident.clone(), rel);
        route_mod_names.insert(idx, (ident, fns));
    }

    let mut mod_decls = String::new();
    for (ident, rel) in &sorted_mods {
        mod_decls.push_str(&format!(
            "#[cfg(server)]\n#[path = \"{rel}\"]\npub mod {ident};\n"
        ));
    }

    let manifest = generate_routes_manifest(tree);
    let route_bindings = build_route_bindings(tree, &conv_mod_names, &route_mod_names, "");
    let router_body = if route_bindings.is_empty() {
        "    ::frosh::FsRouter::default()\n".to_owned()
    } else {
        format!("    let mut router = ::frosh::FsRouter::default();\n{route_bindings}    router\n")
    };

    Ok(format!(
        "{GENERATED_ROUTES_HEADER} — do not edit manually.\n\
         // Regenerate with `frosh gen` (also run automatically by `frosh dev` and `frosh build`).\n\
         #![allow(dead_code, unused_imports)]\n\n\
         {mod_decls}\n\
         {manifest}\n\
         #[cfg(server)]\n\
         pub fn build_fs_router() -> ::frosh::FsRouter<{state_type}> {{\n\
         {router_body}\
         }}\n"
    ))
}

// [spec:frosh:req:routing.generated-module]
pub fn write_routes_module(
    project_root: &Path,
    state_type: Option<&str>,
) -> io::Result<Option<PathBuf>> {
    let tree = scan_routes(project_root)?;
    if !tree.routes_root.is_dir() {
        return Ok(None);
    }
    let resolved_state = match state_type {
        Some(s) => s.to_owned(),
        None => detect_frosh_state_type(project_root)?.unwrap_or_else(|| "()".to_owned()),
    };
    let target = tree.routes_root.join("mod.rs");
    if target.is_file() {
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
        let generated = generate_routes_module(&tree, &resolved_state)?;
        if existing == generated {
            return Ok(Some(target));
        }
        fs::write(&target, generated)?;
        return Ok(Some(target));
    }
    let generated = generate_routes_module(&tree, &resolved_state)?;
    fs::write(&target, generated)?;
    Ok(Some(target))
}

// [spec:frosh:req:routing.auto-router-codegen]
// [spec:frosh:req:ssr.context-layouts]
// [spec:frosh:req:cli.generated-cfgs]
pub fn generate_fs_router(tree: &RouteTree, state_type: &str) -> io::Result<String> {
    let mut conv_mod_names: BTreeMap<String, (String, BTreeMap<String, usize>)> = BTreeMap::new();
    let mut route_mod_names: BTreeMap<usize, (String, BTreeMap<String, usize>)> = BTreeMap::new();
    let mut mod_decls = String::new();

    for (idx, (mod_path, file_path)) in tree.convention_files.iter().enumerate() {
        let src = fs::read_to_string(file_path)?;
        let fns = scan_pub_fns(&src);
        let ident = format!("_conv_{idx}");
        let rel = relative_path_lit(&tree.routes_root, file_path)
            .unwrap_or_else(|_| escape_path_lit(file_path));
        mod_decls.push_str(&format!("    #[path = \"{rel}\"]\n    pub mod {ident};\n"));
        conv_mod_names.insert(mod_path.clone(), (ident, fns));
    }

    for (idx, route) in tree.routes.iter().enumerate() {
        let src = fs::read_to_string(&route.source_file)?;
        let fns = scan_pub_fns(&src);
        let has_methods = ["get", "post", "put", "delete"]
            .iter()
            .any(|m| fns.contains_key(*m));
        let has_page = fns.contains_key("page");
        if !has_methods && !has_page {
            continue;
        }

        let ident = format!("_route_{idx}");
        let rel = relative_path_lit(&tree.routes_root, &route.source_file)
            .unwrap_or_else(|_| escape_path_lit(&route.source_file));
        mod_decls.push_str(&format!("    #[path = \"{rel}\"]\n    pub mod {ident};\n"));
        route_mod_names.insert(idx, (ident, fns));
    }

    let route_bindings =
        build_route_bindings(tree, &conv_mod_names, &route_mod_names, "__frosh_routes::");
    let routes_root_attr = if tree.routes_root.as_os_str().is_empty() {
        String::new()
    } else {
        format!("#[path = \"{}\"]\n", escape_path_lit(&tree.routes_root))
    };

    Ok(format!(
        "#[cfg(server)]\n\
         #[allow(dead_code)]\n\
         {routes_root_attr}\
         pub mod __frosh_routes {{\n\
         {mod_decls}\
         }}\n\n\
         #[cfg(server)]\n\
         pub fn build_fs_router() -> ::frosh::FsRouter<{state_type}> {{\n\
             let mut router = ::frosh::FsRouter::default();\n\
         {route_bindings}\
             router\n\
         }}\n"
    ))
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::time::{SystemTime, UNIX_EPOCH};

    use super::{
        ConventionKind, GENERATED_ROUTES_HEADER, ParsedSegment, Segment, detect_frosh_state_type,
        format_rerun_directives, generate_fs_router, generate_routes_manifest,
        generate_routes_module, parse_route_segment, scan_routes, write_routes_module,
    };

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
    fn generate_fs_router_wires_conventions_and_handlers() {
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("frosh-auto-router-{unique}"));
        fs::create_dir_all(dir.join("routes/blog")).unwrap();
        fs::create_dir_all(dir.join("routes/(marketing)")).unwrap();

        fs::write(
            dir.join("routes/_app.rs"),
            "pub fn app_wrapper(inner: String) -> String { inner }\n",
        )
        .unwrap();
        fs::write(
            dir.join("routes/_layout.rs"),
            "pub fn layout(inner: String) -> String { inner }\n",
        )
        .unwrap();
        fs::write(
            dir.join("routes/_middleware.rs"),
            "pub fn middleware() {}\n",
        )
        .unwrap();
        fs::write(dir.join("routes/_error.rs"), "pub async fn error() {}\n").unwrap();
        fs::write(
            dir.join("routes/blog/[slug].rs"),
            "pub async fn get() {}\npub async fn post() {}\n",
        )
        .unwrap();
        fs::write(
            dir.join("routes/(marketing)/about.rs"),
            "pub async fn page() {}\n",
        )
        .unwrap();

        let tree = scan_routes(&dir).unwrap();
        let code = generate_fs_router(&tree, "crate::AppState").unwrap();

        assert!(code.contains("pub fn build_fs_router() -> ::frosh::FsRouter<crate::AppState>"));
        assert!(code.contains("::frosh::FsRoute::new(\"/blog/:slug\")"));
        assert!(code.contains(".get(__frosh_routes::_route_"));
        assert!(code.contains(".post(__frosh_routes::_route_"));
        assert!(code.contains("::frosh::FsRoute::page(\"/about\", __frosh_routes::_route_"));
        assert!(code.contains(".with_app_wrapper(__frosh_routes::"));
        assert!(code.contains(".with_layout(__frosh_routes::"));
        assert!(code.contains(".with_middlewares(__frosh_routes::"));
        assert!(code.contains(".with_error_handler(__frosh_routes::"));
        assert!(code.contains("#[cfg(server)]\n#[allow(dead_code)]\n"));
        assert!(code.contains("#[cfg(server)]\npub fn build_fs_router()"));
        assert!(!code.contains("target_arch"));

        let _ = fs::remove_dir_all(&dir);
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
        let code = generate_fs_router(&tree, "crate::State").unwrap();

        assert!(code.contains(".with_page(__frosh_routes::_route_0::page)"));
        assert!(code.contains(".get(__frosh_routes::_route_0::get)"));
        assert!(code.contains(".with_rsx_app_wrapper(__frosh_routes::"));
        assert!(code.contains(".with_rsx_layout(__frosh_routes::"));

        let _ = fs::remove_dir_all(&dir);
    }

    // [spec:frosh:req:routing.generated-module/test]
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

        let written = write_routes_module(&dir, None).unwrap().unwrap();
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
        assert_eq!(
            write_routes_module(&dir, None).unwrap(),
            Some(written.clone())
        );

        fs::write(&written, "// hand-written routes module\n").unwrap();
        assert!(write_routes_module(&dir, None).is_err());

        let _ = fs::remove_dir_all(&dir);
    }
}
