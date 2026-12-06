use dioxus::prelude::*;

pub const IS_BROWSER: bool = cfg!(target_arch = "wasm32");

// [spec:frosh:req:security.csrf]
#[component]
pub fn CsrfInput(
    token: String,
    #[props(default = "_frosh_csrf".to_owned())] name: String,
) -> Element {
    rsx! {
        input {
            r#type: "hidden",
            name: "{name}",
            value: "{token}",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{CsrfInputProps, IS_BROWSER};

    #[test]
    fn is_browser_false_on_native_target() {
        const { assert!(!IS_BROWSER) };
    }

    // [spec:frosh:req:security.csrf/test]
    #[test]
    fn csrf_input_props_preserve_token_and_name() {
        let props = CsrfInputProps::builder().token("abc123".to_owned()).build();
        assert_eq!(props.token, "abc123");
        assert_eq!(props.name, "_frosh_csrf");
    }
}
