use std::mem;

use proc_macro2::TokenStream as TokenStream2;
use quote::{format_ident, quote};
use syn::parse::{Parse, ParseStream};
use syn::punctuated::Punctuated;
use syn::{Expr, ExprLit, FnArg, Ident, ItemFn, Lit, Meta, PathSegment, Token, Type, parse_quote};

struct TestArgs {
    seeds: Vec<u64>,
    max_retries: usize,
    max_iterations: usize,
    on_failure: TokenStream2,
}

impl Parse for TestArgs {
    fn parse(input: ParseStream<'_>) -> syn::Result<Self> {
        let mut seeds = Vec::new();
        let mut max_retries = 0usize;
        let mut max_iterations = 1usize;
        let mut on_failure = quote!(::core::option::Option::None);

        let metas = Punctuated::<Meta, Token![,]>::parse_terminated(input)?;
        for meta in metas {
            let ident = meta_ident(&meta)?;
            match (&meta, ident.as_str()) {
                (Meta::NameValue(nv), "retries") => {
                    max_retries = parse_u64_expr(&nv.value)? as usize;
                }
                (Meta::NameValue(nv), "iterations") => {
                    max_iterations = parse_u64_expr(&nv.value)? as usize;
                }
                (Meta::NameValue(nv), "seed") => {
                    seeds.push(parse_u64_expr(&nv.value)?);
                }
                (Meta::List(list), "seeds") => {
                    let parsed: Punctuated<Expr, Token![,]> =
                        list.parse_args_with(Punctuated::parse_terminated)?;
                    for expr in parsed {
                        seeds.push(parse_u64_expr(&expr)?);
                    }
                }
                (Meta::NameValue(nv), "on_failure") => {
                    let Expr::Lit(ExprLit {
                        lit: Lit::Str(name),
                        ..
                    }) = &nv.value
                    else {
                        return Err(syn::Error::new_spanned(
                            &nv.value,
                            "on_failure argument must be a string path",
                        ));
                    };
                    let mut segments = Punctuated::new();
                    for part in name.value().split("::") {
                        if part.is_empty() {
                            return Err(syn::Error::new_spanned(
                                name,
                                "on_failure path contains an empty segment",
                            ));
                        }
                        segments.push(PathSegment::from(Ident::new(part, name.span())));
                    }
                    let path = syn::Path {
                        leading_colon: None,
                        segments,
                    };
                    on_failure = quote!(::core::option::Option::Some(#path));
                }
                _ => {
                    return Err(syn::Error::new_spanned(
                        &meta,
                        format!(
                            "unsupported #[frosh::test] argument `{ident}`; \
                             expected `seed`, `seeds(...)`, `iterations`, `retries`, or `on_failure`"
                        ),
                    ));
                }
            }
        }

        Ok(Self {
            seeds,
            max_retries,
            max_iterations,
            on_failure,
        })
    }
}

fn meta_ident(meta: &Meta) -> syn::Result<String> {
    let path = match meta {
        Meta::NameValue(nv) => &nv.path,
        Meta::List(list) => &list.path,
        Meta::Path(path) => {
            return Err(syn::Error::new_spanned(
                path,
                "invalid #[frosh::test] argument",
            ));
        }
    };
    path.get_ident()
        .map(ToString::to_string)
        .ok_or_else(|| syn::Error::new_spanned(path, "expected simple argument name"))
}

fn parse_u64_expr(expr: &Expr) -> syn::Result<u64> {
    if let Expr::Lit(ExprLit {
        lit: Lit::Int(int), ..
    }) = expr
    {
        return int.base10_parse::<u64>();
    }
    Err(syn::Error::new_spanned(expr, "expected integer literal"))
}

// [spec:frosh:req:testing.macro]
pub fn expand_test(attr: TokenStream2, item: TokenStream2) -> syn::Result<TokenStream2> {
    let args: TestArgs = syn::parse2(attr)?;
    let mut inner_fn: ItemFn = syn::parse2(item)?;

    let outer_attrs = mem::take(&mut inner_fn.attrs);
    let outer_vis = mem::replace(&mut inner_fn.vis, syn::Visibility::Inherited);
    let inner_name = format_ident!("__frosh_test_{}", inner_fn.sig.ident);
    let outer_name = mem::replace(&mut inner_fn.sig.ident, inner_name.clone());

    let mut cx_vars = TokenStream2::new();
    let mut call_args = TokenStream2::new();

    for (ix, input) in inner_fn.sig.inputs.iter().enumerate() {
        let FnArg::Typed(pat_ty) = input else {
            return Err(syn::Error::new_spanned(
                input,
                "#[frosh::test] functions cannot take `self`",
            ));
        };
        match &*pat_ty.ty {
            Type::Path(path) => {
                let last = path.path.segments.last().map(|s| s.ident.to_string());
                match last.as_deref() {
                    Some("StdRng") => {
                        call_args.extend(quote!(
                            <::frosh::test::StdRng as ::frosh::test::SeedableRng>::seed_from_u64(
                                _seed
                            ),
                        ));
                    }
                    Some("TestExecutor") => {
                        call_args.extend(quote!(_scheduler.executor(),));
                    }
                    _ => {
                        return Err(syn::Error::new_spanned(
                            &pat_ty.ty,
                            "unsupported #[frosh::test] parameter type; \
                             expected `&TestAppContext`, `&mut TestAppContext`, `StdRng`, or `TestExecutor`",
                        ));
                    }
                }
            }
            Type::Reference(reference) => {
                let is_mut = reference.mutability.is_some();
                let Type::Path(path) = &*reference.elem else {
                    return Err(syn::Error::new_spanned(
                        &pat_ty.ty,
                        "unsupported reference parameter in #[frosh::test]",
                    ));
                };
                let last = path.path.segments.last().map(|s| s.ident.to_string());
                if last.as_deref() == Some("TestAppContext") {
                    let var = format_ident!("__cx_{ix}");
                    if is_mut {
                        cx_vars.extend(quote!(
                            let mut #var = ::frosh::test::TestAppContext::from_scheduler(_scheduler.clone());
                        ));
                        call_args.extend(quote!(&mut #var,));
                    } else {
                        cx_vars.extend(quote!(
                            let #var = ::frosh::test::TestAppContext::from_scheduler(_scheduler.clone());
                        ));
                        call_args.extend(quote!(&#var,));
                    }
                } else {
                    return Err(syn::Error::new_spanned(
                        &pat_ty.ty,
                        "unsupported reference parameter in #[frosh::test]; \
                         expected `&TestAppContext` or `&mut TestAppContext`",
                    ));
                }
            }
            _ => {
                return Err(syn::Error::new_spanned(
                    &pat_ty.ty,
                    "unsupported parameter type in #[frosh::test]",
                ));
            }
        }
    }

    let seeds = &args.seeds;
    let max_iterations = args.max_iterations;
    let max_retries = args.max_retries;
    let on_failure = &args.on_failure;

    let invoke = if inner_fn.sig.asyncness.is_some() {
        quote! {
            ::frosh::test::assert_test_result(
                _scheduler.block_on(#inner_name(#call_args)),
            );
        }
    } else {
        quote! {
            ::frosh::test::assert_test_result(#inner_name(#call_args));
        }
    };

    let mut outer: ItemFn = parse_quote! {
        #[::core::prelude::v1::test]
        #outer_vis fn #outer_name() {
            #inner_fn

            ::frosh::test::run_test(
                #max_iterations,
                &[#(#seeds),*],
                #max_retries,
                &mut |_scheduler, _seed| {
                    #cx_vars
                    #invoke
                },
                #on_failure,
            );
        }
    };
    outer.attrs.extend(outer_attrs);

    Ok(quote!(#outer))
}

#[cfg(test)]
mod tests {
    use quote::quote;

    use super::expand_test;

    #[test]
    fn test_macro_expands_sync_async_and_arguments() -> Result<(), String> {
        struct Report {
            async_expanded: String,
            sync_expanded: String,
            invalid_rejected: bool,
        }

        fn produce() -> Report {
            let async_expanded = expand_test(
                quote!(
                    iterations = 5,
                    seeds(7, 11),
                    retries = 2,
                    on_failure = "diag::dump"
                ),
                quote! {
                    async fn checks_flow(
                        cx: &mut TestAppContext,
                        rng: StdRng,
                        exec: TestExecutor,
                    ) -> Result<(), String> {
                        Ok(())
                    }
                },
            )
            .map_or_else(|e| e.to_string(), |t| t.to_string());

            let sync_expanded = expand_test(
                quote!(seed = 42),
                quote! {
                    fn sync_case(cx: &TestAppContext) {}
                },
            )
            .map_or_else(|e| e.to_string(), |t| t.to_string());

            let invalid_rejected = expand_test(quote!(bogus = 1), quote! { fn bad() {} }).is_err();

            Report {
                async_expanded,
                sync_expanded,
                invalid_rejected,
            }
        }

        fn assert_report(
            Report {
                async_expanded,
                sync_expanded,
                invalid_rejected,
            }: Report,
        ) -> Result<(), String> {
            for needle in [
                ":: frosh :: test :: run_test",
                "5usize",
                "& [7u64 , 11u64]",
                "2usize",
                "Some (diag :: dump)",
                "block_on",
                "seed_from_u64 (_seed)",
                "_scheduler . executor ()",
                "assert_test_result",
            ] {
                if !async_expanded.contains(needle) {
                    return Err(format!(
                        "async expansion missing `{needle}`: {async_expanded}"
                    ));
                }
            }
            if !sync_expanded.contains("& [42u64]") || sync_expanded.contains("block_on") {
                return Err(format!("unexpected sync expansion: {sync_expanded}"));
            }
            if !invalid_rejected {
                return Err("expected unknown attribute argument to fail".to_owned());
            }
            Ok(())
        }

        assert_report(produce())
    }
}
