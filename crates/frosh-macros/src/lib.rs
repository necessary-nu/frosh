mod test_macro;

use proc_macro::TokenStream;
use proc_macro2::TokenStream as TokenStream2;
use quote::{format_ident, quote};
use syn::parse::{Parse, ParseStream};
use syn::{FnArg, Ident, ItemFn, LitStr, Pat, Token, Type};

struct IslandArgs {
    wrapper: Option<String>,
}

impl Parse for IslandArgs {
    fn parse(input: ParseStream<'_>) -> syn::Result<Self> {
        let mut wrapper = None;
        while !input.is_empty() {
            let ident: Ident = input.parse()?;
            if ident == "wrapper" {
                let _eq: Token![=] = input.parse()?;
                let lit: LitStr = input.parse()?;
                wrapper = Some(lit.value());
            } else {
                return Err(syn::Error::new(
                    ident.span(),
                    format!("unsupported #[island] argument `{ident}`; expected `wrapper`"),
                ));
            }
            if input.peek(Token![,]) {
                let _comma: Token![,] = input.parse()?;
            }
        }
        Ok(Self { wrapper })
    }
}

// [spec:frosh:req:islands.wrapper-names]
// [spec:frosh:req:islands.unserializable-props]
// [spec:frosh:def:islands.attribute]
fn expand_island(attr: TokenStream2, item: TokenStream2) -> syn::Result<TokenStream2> {
    let args: IslandArgs = syn::parse2(attr)?;
    let func: ItemFn = syn::parse2(item)?;

    let vis = &func.vis;
    let fn_name = &func.sig.ident;
    let fn_name_str = fn_name.to_string();
    let inner_name = format_ident!("__frosh_inner_{fn_name}");
    let inner_props_name = format_ident!("__frosh_inner_{fn_name}Props");
    let wire_name = format_ident!("__frosh_wire_{fn_name}");
    let wire_ref_name = format_ident!("__frosh_wire_ref_{fn_name}");
    let hydrate_name = format_ident!("__frosh_hydrate_{fn_name}");
    let body = &func.block;
    let ret = &func.sig.output;

    let mut param_idents: Vec<Ident> = Vec::new();
    let mut param_types: Vec<Type> = Vec::new();
    let mut inner_params: Vec<TokenStream2> = Vec::new();

    for input in &func.sig.inputs {
        match input {
            FnArg::Typed(pat_type) => {
                let Pat::Ident(pat_ident) = pat_type.pat.as_ref() else {
                    return Err(syn::Error::new_spanned(
                        &pat_type.pat,
                        "#[island] parameters must be simple identifiers",
                    ));
                };
                param_idents.push(pat_ident.ident.clone());
                param_types.push((*pat_type.ty).clone());
                inner_params.push(quote! { #pat_type });
            }
            FnArg::Receiver(recv) => {
                return Err(syn::Error::new_spanned(
                    recv,
                    "#[island] functions cannot take `self`",
                ));
            }
        }
    }

    let wrapper_expr = match &args.wrapper {
        Some(tag) => quote! { ::core::option::Option::Some(#tag) },
        None => quote! { ::core::option::Option::None },
    };

    // The rule is `frosh-core`'s, which a macro crate cannot call, so the
    // expansion asks it at compile time.
    let wrapper_check = args.wrapper.as_ref().map(|tag| {
        quote! {
            const _: () = ::core::assert!(
                ::frosh::html_scan::is_wrapper_name(#tag),
                "the wrapper of an island must be the lowercase name of an element that holds markup",
            );
        }
    });

    let outer_params: Vec<TokenStream2> = inner_params
        .iter()
        .cloned()
        .chain(std::iter::once(
            quote! { #[props(optional)] frosh_key: ::core::option::Option<::std::string::String> },
        ))
        .collect();

    // Dioxus generates no props struct for a component without parameters.
    let (inner_props_type, inner_props, inner_call) = if param_idents.is_empty() {
        (quote! { () }, quote! { () }, quote! { #inner_name() })
    } else {
        let props = quote! { #inner_props_name { #(#param_idents,)* } };
        (
            quote! { #inner_props_name },
            props.clone(),
            quote! { #inner_name(#props) },
        )
    };

    let ssr_serialize_props = if param_idents.is_empty() {
        quote! {
            let props_json = ::frosh::serde_json::Value::Object(
                ::frosh::serde_json::Map::new(),
            );
        }
    } else {
        quote! {
            let wire = #wire_ref_name {
                #(#param_idents: &#param_idents,)*
            };
            let ::core::option::Option::Some(props_json) =
                ::frosh::island::serialize_island_props(#fn_name_str, &wire)
            else {
                return #inner_call;
            };
        }
    };

    let (wire_def, decode_props) = if param_idents.is_empty() {
        (quote! {}, quote! { ::core::result::Result::Ok(()) })
    } else {
        (
            quote! {
                #[allow(non_camel_case_types)]
                #[derive(::frosh::serde::Deserialize)]
                #[serde(crate = "::frosh::serde")]
                #vis struct #wire_name {
                    #(pub #param_idents: #param_types,)*
                }
            },
            quote! {
                let wire: #wire_name = props.read()?;
                ::core::result::Result::Ok(
                    #inner_props_name { #(#param_idents: wire.#param_idents,)* }
                )
            },
        )
    };

    let ssr_wire_ref_def = if param_idents.is_empty() {
        quote! {}
    } else {
        quote! {
            #[allow(non_camel_case_types)]
            #[derive(::frosh::serde::Serialize)]
            #[serde(crate = "::frosh::serde")]
            struct #wire_ref_name<'a> {
                #(#param_idents: &'a #param_types,)*
            }
        }
    };

    Ok(quote! {
        #wrapper_check

        #wire_def

        #[allow(non_snake_case)]
        #[::frosh::dioxus::prelude::component]
        #vis fn #inner_name(#(#inner_params),*) #ret #body

        #[allow(non_snake_case)]
        #vis fn #hydrate_name(
            #[allow(unused_variables)] props: &::frosh::json::Json,
        ) -> ::core::result::Result<#inner_props_type, ::frosh::json::JsonError> {
            #decode_props
        }

        #[allow(non_snake_case)]
        #[::frosh::dioxus::prelude::component]
        #vis fn #fn_name(#(#outer_params),*) #ret {
            #[cfg(target_arch = "wasm32")]
            {
                let _ = frosh_key;
                #inner_call
            }

            #[cfg(not(target_arch = "wasm32"))]
            {
                #ssr_wire_ref_def
                if ::frosh::island::is_inside_island() {
                    let _ = frosh_key;
                    return #inner_call;
                }

                #ssr_serialize_props
                ::frosh::island::render_island_boundary(
                    #fn_name_str,
                    #wrapper_expr,
                    frosh_key,
                    props_json,
                    #inner_props,
                    #inner_name,
                )
            }
        }
    })
}

// [spec:frosh:def:islands.attribute]
#[proc_macro_attribute]
pub fn island(attr: TokenStream, item: TokenStream) -> TokenStream {
    match expand_island(attr.into(), item.into()) {
        Ok(tokens) => tokens.into(),
        Err(err) => err.to_compile_error().into(),
    }
}

/// Runs a test function inside Frosh's deterministic headless test harness.
// [spec:frosh:req:testing.macro]
#[proc_macro_attribute]
pub fn test(attr: TokenStream, item: TokenStream) -> TokenStream {
    match test_macro::expand_test(attr.into(), item.into()) {
        Ok(tokens) => tokens.into(),
        Err(err) => err.to_compile_error().into(),
    }
}

#[cfg(test)]
mod tests {
    use quote::quote;

    use super::expand_island;

    // [spec:frosh:req:islands.unserializable-props/test]
    #[test]
    fn unserializable_props_fall_back_to_the_component() -> Result<(), String> {
        struct Report {
            expanded: String,
        }

        fn produce() -> Report {
            let expanded = expand_island(
                quote! {},
                quote! {
                    pub fn Counter(initial: i32) -> Element {
                        rsx! { button { "{initial}" } }
                    }
                },
            );
            Report {
                expanded: expanded.map_or_else(|err| err.to_string(), |tokens| tokens.to_string()),
            }
        }

        fn assert_report(Report { expanded }: Report) -> Result<(), String> {
            let fallback = quote! {
                else {
                    return __frosh_inner_Counter(__frosh_inner_CounterProps { initial, });
                }
            }
            .to_string();
            if !expanded.contains(&fallback) || expanded.contains("expect") {
                return Err(format!("expected a fallback, not a panic, got {expanded}"));
            }
            Ok(())
        }

        assert_report(produce())
    }

    // [spec:frosh:def:islands.attribute/test]
    #[test]
    fn island_macro_expands_default_and_custom_wrapper() {
        let out = expand_island(
            quote! {},
            quote! {
                pub fn Counter(initial: i32) -> Element {
                    rsx! { button { "{initial}" } }
                }
            },
        )
        .unwrap()
        .to_string();
        assert!(out.contains("__frosh_inner_Counter"));
        assert!(out.contains("__frosh_wire_Counter"));
        assert!(out.contains("__frosh_wire_ref_Counter"));
        assert!(!out.contains("Clone :: clone"));
        assert!(out.contains("render_island_boundary"));
        assert!(out.contains("is_inside_island"));

        let empty = expand_island(
            quote! {},
            quote! {
                pub fn Toggle() -> Element {
                    rsx! { button { "toggle" } }
                }
            },
        )
        .unwrap()
        .to_string();
        assert!(!empty.contains("__frosh_wire_ref_Toggle"));
        assert!(empty.contains("Map :: new ()"));

        let wrapped = expand_island(
            quote! { wrapper = "tbody" },
            quote! {
                pub fn TableRows(rows: Vec<String>) -> Element {
                    rsx! { tr {} }
                }
            },
        )
        .unwrap()
        .to_string();
        assert!(wrapped.contains("Some (\"tbody\")"));

        let bad = expand_island(
            quote! { unknown = "x" },
            quote! { pub fn Bad() -> Element { rsx! {} } },
        );
        assert!(bad.is_err());
    }

    // [spec:frosh:req:islands.wrapper-names/test]
    #[test]
    fn wrappers_are_checked_when_compiling() -> Result<(), String> {
        struct Report {
            default: String,
            custom: String,
        }

        fn expand(args: proc_macro2::TokenStream) -> String {
            let component = quote! {
                pub fn Rows(label: String) -> Element {
                    rsx! { "{label}" }
                }
            };
            expand_island(args, component).unwrap().to_string()
        }

        fn produce() -> Report {
            Report {
                default: expand(quote! {}),
                custom: expand(quote! { wrapper = "a b" }),
            }
        }

        fn assert_report(Report { default, custom }: Report) -> Result<(), String> {
            let check = concat!(
                "const _ : () = :: core :: assert ! ",
                "(:: frosh :: html_scan :: is_wrapper_name (\"a b\") ,",
            );
            if !custom.starts_with(check) {
                return Err(format!("the wrapper is not checked: {custom}"));
            }
            if default.contains("is_wrapper_name") {
                return Err(format!("the default wrapper needs no check: {default}"));
            }
            Ok(())
        }

        assert_report(produce())
    }

    // [spec:frosh:def:islands.attribute/test]
    #[test]
    fn propless_islands_use_no_props_struct() -> Result<(), String> {
        struct Report {
            propless: String,
            with_props: String,
        }

        fn produce() -> Report {
            let expand = |item| expand_island(quote! {}, item).unwrap().to_string();
            Report {
                propless: expand(quote! { pub fn Toggle() -> Element { rsx! {} } }),
                with_props: expand(quote! { pub fn Toggle(on: bool) -> Element { rsx! {} } }),
            }
        }

        fn assert_report(
            Report {
                propless,
                with_props,
            }: Report,
        ) -> Result<(), String> {
            let inner_props = "__frosh_inner_ToggleProps";
            if propless.contains(inner_props) {
                return Err(format!("Dioxus generates no such struct: {propless}"));
            }
            if !propless.contains("return __frosh_inner_Toggle () ;") {
                return Err(format!("a nested island gets no arguments: {propless}"));
            }
            if !with_props.contains(inner_props) {
                return Err(format!("props must reach the component: {with_props}"));
            }
            Ok(())
        }

        assert_report(produce())
    }
}
