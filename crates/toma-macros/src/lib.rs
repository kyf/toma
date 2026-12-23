//! Compile free async functions into typed Toma tool constructors.
use proc_macro::TokenStream;
use quote::quote;
use syn::{
    Error, FnArg, GenericArgument, ItemFn, LitStr, PathArguments, ReturnType, Type,
    parse_macro_input,
};

/// Turn an async function with signature `(&Scope, Input) -> Result<Output>`
/// into a zero-argument tool constructor. Use Tool directly for stateful handlers.
#[proc_macro_attribute]
pub fn tool(args: TokenStream, input: TokenStream) -> TokenStream {
    let mut name = None;
    let mut description = None;
    let options = syn::meta::parser(|meta| {
        let slot = if meta.path.is_ident("name") {
            &mut name
        } else if meta.path.is_ident("description") {
            &mut description
        } else {
            return Err(meta.error("expected name or description"));
        };
        if slot.is_some() {
            return Err(meta.error("duplicate tool setting"));
        }
        let value: LitStr = meta.value()?.parse()?;
        if value.value().trim().is_empty() {
            return Err(meta.error("empty tool setting"));
        }
        *slot = Some(value);
        Ok(())
    });
    parse_macro_input!(args with options);
    let function = parse_macro_input!(input as ItemFn);
    expand(function, name, description).unwrap_or_else(|e| e.into_compile_error().into())
}

fn expand(
    function: ItemFn,
    name: Option<LitStr>,
    description: Option<LitStr>,
) -> syn::Result<TokenStream> {
    let sig = &function.sig;
    let ident = &sig.ident;
    let invalid = || {
        Error::new_spanned(
            sig,
            "expected async fn tool_name(scope: &Scope, input: Input) -> Result<Output>",
        )
    };
    if sig.asyncness.is_none()
        || sig.inputs.len() != 2
        || sig.receiver().is_some()
        || !sig.generics.params.is_empty()
        || sig.abi.is_some()
        || sig.variadic.is_some()
        || !matches!(sig.safety, syn::Safety::Default)
    {
        return Err(invalid());
    }
    let FnArg::Typed(input) = &sig.inputs[1] else {
        return Err(invalid());
    };
    let input = &input.ty;
    let ReturnType::Type(_, ty) = &sig.output else {
        return Err(invalid());
    };
    let Type::Path(path) = ty.as_ref() else {
        return Err(invalid());
    };
    let result = path.path.segments.last().ok_or_else(invalid)?;
    if result.ident != "Result" {
        return Err(invalid());
    }
    let PathArguments::AngleBracketed(args) = &result.arguments else {
        return Err(invalid());
    };
    let Some(GenericArgument::Type(output)) = args.args.first() else {
        return Err(invalid());
    };
    let name = name.unwrap_or_else(|| LitStr::new(&ident.to_string(), ident.span()));
    let description =
        description.ok_or_else(|| Error::new_spanned(ident, "missing tool description"))?;
    let attrs = &function.attrs;
    let vis = &function.vis;
    let body = &function.block;
    Ok(quote!{
        #(#attrs)*
        #vis fn #ident()->impl ::toma::Tool<Input=#input,Output=#output>{
            struct Handler;
            #[::toma::async_trait]
            impl ::toma::Tool for Handler {
                type Input=#input;
                type Output=#output;
                fn name(&self)->&str{#name}
                fn description(&self)->&str{#description}
                async fn execute(&self,scope:&::toma::Scope,value:Self::Input)->::toma::Result<Self::Output>{
                    #sig #body
                    #ident(scope,value).await
                }
            }
            Handler
        }
    }.into())
}
