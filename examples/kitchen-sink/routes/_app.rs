//! Also the wrapper of the routes that `build_kitchen_sink_app` registers.

pub fn app_wrapper(inner: String) -> String {
    format!(
        "<!DOCTYPE html><html><head><link rel=\"icon\" href=\"/logo.svg\"><title>Frosh Default</title><meta name=\"description\" content=\"Default\"></head><body>{inner}</body></html>"
    )
}
