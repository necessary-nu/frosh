//! Tells which framework a JavaScript island is written for.

use std::fs;
use std::path::Path;

use crate::js_islands::JsFrameworkAdapter;

/// Goes by what `source` says itself, then by the settings of its project, and
/// takes a component that nothing is said about for one of Preact.
// [spec:frosh:req:islands.js-bundle+1]
pub(crate) fn detect_js_adapter(source: &str, file: &Path) -> JsFrameworkAdapter {
    for line in source.lines().take(24) {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("// @frosh-adapter") {
            match rest.trim().to_ascii_lowercase().as_str() {
                "preact" => return JsFrameworkAdapter::Preact,
                "react" => return JsFrameworkAdapter::React,
                "vanilla" => return JsFrameworkAdapter::Vanilla,
                _ => {}
            }
        }
    }
    let exports_mount = ["function mount", "async function mount", "const mount"]
        .iter()
        .any(|mount| source.contains(&format!("export {mount}")));
    let is_component = file
        .extension()
        .is_some_and(|ext| ext == "tsx" || ext == "jsx");
    if exports_mount || !is_component {
        return JsFrameworkAdapter::Vanilla;
    }
    let named = source.split("@jsxImportSource").nth(1);
    let named = named.and_then(|rest| rest.split_whitespace().next());
    named
        .and_then(framework_of)
        .or_else(|| imported_framework(source))
        .or_else(|| file.ancestors().skip(1).find_map(framework_set_in))
        .unwrap_or(JsFrameworkAdapter::Preact)
}

/// `package` may be a part of one, as `preact/hooks` is, or a URL of it, and
/// other packages have a part for a framework, as `motion/react` is.
fn framework_of(package: &str) -> Option<JsFrameworkAdapter> {
    if package.starts_with('.') {
        return None;
    }
    let mut parts = package.split(['/', ':', '@']);
    match parts.find(|part| ["preact", "react", "react-dom"].contains(part))? {
        "preact" => Some(JsFrameworkAdapter::Preact),
        _ => Some(JsFrameworkAdapter::React),
    }
}

fn imported_framework(source: &str) -> Option<JsFrameworkAdapter> {
    let texts: Vec<&str> = source.split(['"', '\'']).collect();
    let imports = texts.windows(2).filter(|pair| {
        let before = pair[0].trim_end();
        before.ends_with("from") || before.ends_with("import")
    });
    let found: Vec<_> = imports.filter_map(|pair| framework_of(pair[1])).collect();
    // One for Preact may use packages for React, through `preact/compat`.
    match found.contains(&JsFrameworkAdapter::Preact) {
        true => Some(JsFrameworkAdapter::Preact),
        false => found.first().copied(),
    }
}

/// What a config says of JSX.
#[derive(Default)]
struct JsxSetting {
    transform: Option<String>,
    import_source: Option<String>,
}

fn framework_set_in(dir: &Path) -> Option<JsFrameworkAdapter> {
    let names = ["deno.json", "deno.jsonc", "tsconfig.json", "jsconfig.json"];
    names.iter().find_map(|name| {
        let setting = read_setting(&dir.join(name), 0);
        if let Some(source) = setting.import_source {
            return framework_of(&source);
        }
        // Without another name this transform imports from React.
        let transform = setting.transform?;
        let is_automatic = transform.starts_with("react-jsx") || transform == "precompile";
        is_automatic.then_some(JsFrameworkAdapter::React)
    })
}

fn read_setting(config: &Path, depth: usize) -> JsxSetting {
    let text = fs::read_to_string(config).unwrap_or_default();
    let lines = text.lines().map(str::trim_start);
    let text: String = lines.filter(|line| !line.starts_with("//")).collect();
    // The quoted texts that follow a key, up to the next one.
    let values_of = |key: &str| -> Vec<&str> {
        let after = text.split(&format!("\"{key}\"")).nth(1);
        let after = after.and_then(|rest| rest.trim_start().strip_prefix(':'));
        let value = after.unwrap_or_default().trim_start();
        let end = if value.starts_with('[') { ']' } else { ',' };
        let value = value.split([end, '}']).next().unwrap_or_default();
        value.split('"').skip(1).step_by(2).collect()
    };
    let value_of = |key| values_of(key).first().map(|value| (*value).to_owned());
    let mut setting = JsxSetting {
        transform: value_of("jsx"),
        import_source: value_of("jsxImportSource"),
    };
    // They can go round in circles. The last one counts most.
    let bases = if depth < 8 {
        values_of("extends")
    } else {
        Vec::new()
    };
    for base in bases.iter().rev() {
        let base = config.with_file_name(base);
        let complete = format!("{}.json", base.display());
        let base = match base.is_file() {
            true => read_setting(&base, depth + 1),
            false => read_setting(Path::new(&complete), depth + 1),
        };
        setting.transform = setting.transform.or(base.transform);
        setting.import_source = setting.import_source.or(base.import_source);
    }
    setting
}
