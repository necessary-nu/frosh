pub const IS_BROWSER: bool = cfg!(target_arch = "wasm32");

#[cfg(test)]
mod tests {
    use super::IS_BROWSER;

    #[test]
    fn is_browser_false_on_native_target() {
        const { assert!(!IS_BROWSER) };
    }
}
