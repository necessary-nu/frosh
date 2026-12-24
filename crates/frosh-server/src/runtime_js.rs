const RUNTIME_JS: &str = include_str!("../../../js/runtime.js");
const CLIENT_NAV_JS: &str = include_str!("../../../js/client_nav.js");
const PAGE_HEAD_JS: &str = include_str!("../../../js/page_head.js");
const OWN_MARKUP_JS: &str = include_str!("../../../js/own_markup.js");

/// The script served as `/_frosh/runtime.js`: each module joined to those it
/// imports from, so that a page has one runtime to load.
pub fn client_runtime_js() -> String {
    let (_, page_head) = PAGE_HEAD_JS
        .split_once("} from \"./own_markup.js\";\n")
        .expect("page_head.js starts by importing own_markup.js");
    let (_, runtime) = RUNTIME_JS
        .split_once("} from \"./page_head.js\";\n")
        .expect("runtime.js starts by importing page_head.js");
    let (_, client_nav) = CLIENT_NAV_JS
        .split_once("} from \"./runtime.js\";\n")
        .expect("client_nav.js starts by importing runtime.js");
    [OWN_MARKUP_JS, page_head, runtime, client_nav].concat()
}

#[cfg(test)]
mod tests {
    use super::client_runtime_js;

    #[test]
    fn served_runtime_holds_what_boot_scripts_import() -> Result<(), String> {
        struct Report {
            script: String,
        }

        fn produce() -> Report {
            Report {
                script: client_runtime_js(),
            }
        }

        fn assert_report(Report { script }: Report) -> Result<(), String> {
            for export in [
                "export function installClientNav(",
                "export async function hydrateJsIslands(",
                "export function applyHeadDelta(",
                "export function markPage(",
                "export const readDom = ",
            ] {
                if script.matches(export).count() != 1 {
                    return Err(format!("the runtime needs one `{export}`"));
                }
            }
            if script.lines().any(|line| line.starts_with("import ")) {
                return Err("the runtime would load itself a second time".to_owned());
            }
            Ok(())
        }

        assert_report(produce())
    }
}
