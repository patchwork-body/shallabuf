//! `#[derive(DeserializeTagFirst)]` deserializes an internally tagged enum in one pass,
//! reading its tag from the object's first key.
//!
//! serde's own derive accepts the tag anywhere in the object,
//! so it copies the whole object into its own buffer before it knows the variant,
//! then deserializes the variant from that copy.
//! The copy costs time,
//! and a field that reads the original input, such as `serde_json::value::RawValue`, fails on it.
//! With the tag first, each variant's fields are deserialized straight from the input;
//! an object whose first key isn't the tag is refused.
//!
//! The derive reads the same `#[serde(...)]` attributes as serde's `Serialize`,
//! so both agree on every name:
//! `tag` (required) and `rename_all` on the enum, `rename` on a variant.
//! Any other attribute on the enum or a variant is a compile error, not silently ignored.
//! A field's `#[serde(...)]` attributes apply to it as they would on a struct's field.
//!
//! Variants are units or have named fields.
//! The generated code names `::serde`, so the deriving crate depends on serde.
//!
//! ```
//! use serde::Serialize;
//! use serde_tag_first::DeserializeTagFirst;
//!
//! #[derive(Debug, PartialEq, Serialize, DeserializeTagFirst)]
//! #[serde(tag = "type", rename_all = "snake_case")]
//! enum Message {
//!     Ping,
//!     Join { channel: String },
//! }
//!
//! let join = serde_json::from_str::<Message>(r#"{"type":"join","channel":"c"}"#)?;
//! assert_eq!(join, Message::Join { channel: "c".to_owned() });
//!
//! assert!(serde_json::from_str::<Message>(r#"{"channel":"c","type":"join"}"#).is_err());
//! # Ok::<(), serde_json::Error>(())
//! ```

use proc_macro::TokenStream;
use proc_macro2::TokenStream as TokenStream2;
use quote::{format_ident, quote};
use syn::{
    Attribute, Data, DeriveInput, Error, Fields, Ident, LitStr, Result, Variant, parse_macro_input,
};

/// Derives `serde::Deserialize` for an internally tagged enum whose tag is the object's first key.
#[proc_macro_derive(DeserializeTagFirst, attributes(serde))]
pub fn derive_deserialize_tag_first(input: TokenStream) -> TokenStream {
    let input = parse_macro_input!(input as DeriveInput);

    expand(&input)
        .unwrap_or_else(Error::into_compile_error)
        .into()
}

fn expand(input: &DeriveInput) -> Result<TokenStream2> {
    let Data::Enum(data) = &input.data else {
        return Err(Error::new_spanned(
            &input.ident,
            "DeserializeTagFirst derives only for enums",
        ));
    };

    if !input.generics.params.is_empty() {
        return Err(Error::new_spanned(
            &input.generics,
            "DeserializeTagFirst doesn't support generic enums",
        ));
    }

    let attrs = EnumAttrs::parse(&input.attrs, &input.ident)?;
    let name = &input.ident;
    let tag = &attrs.tag;
    let expecting = format!("an object whose first key is `{tag}`");
    let not_first = format!("`{tag}` isn't the first key");

    let mut tag_values = Vec::new();
    let mut kinds = Vec::new();
    let mut fields_structs = Vec::new();
    let mut arms = Vec::new();

    for (i, variant) in data.variants.iter().enumerate() {
        let kind = format_ident!("__Variant{i}");
        let (definition, arm) = variant_parts(name, &kind, variant)?;

        tag_values.push(tag_value(variant, attrs.rename_all)?);
        kinds.push(kind);
        fields_structs.push(definition);
        arms.push(arm);
    }

    let is_tag = is_tag(tag);

    Ok(quote! {
        const _: () = {
            #(
                #[derive(::serde::Deserialize)]
                #fields_structs
            )*

            /// The variant named by the tag's value.
            #[derive(::serde::Deserialize)]
            enum __Kind {
                #(
                    #[serde(rename = #tag_values)]
                    #kinds,
                )*
            }

            #is_tag

            struct __Visitor;

            impl<'de> ::serde::de::Visitor<'de> for __Visitor {
                type Value = #name;

                fn expecting(&self, __f: &mut ::core::fmt::Formatter<'_>) -> ::core::fmt::Result {
                    __f.write_str(#expecting)
                }

                fn visit_map<__A>(self, mut __map: __A) -> ::core::result::Result<#name, __A::Error>
                where
                    __A: ::serde::de::MapAccess<'de>,
                {
                    if !::core::matches!(__map.next_key::<__IsTag>()?, ::core::option::Option::Some(__IsTag(true))) {
                        return ::core::result::Result::Err(
                            <__A::Error as ::serde::de::Error>::custom(#not_first),
                        );
                    }

                    let __kind = __map.next_value::<__Kind>()?;
                    let __fields = ::serde::de::value::MapAccessDeserializer::new(__map);

                    match __kind {
                        #(#arms)*
                    }
                }
            }

            impl<'de> ::serde::Deserialize<'de> for #name {
                fn deserialize<__D>(__deserializer: __D) -> ::core::result::Result<Self, __D::Error>
                where
                    __D: ::serde::Deserializer<'de>,
                {
                    __deserializer.deserialize_map(__Visitor)
                }
            }
        };
    })
}

/// The struct that reads `variant`'s fields, and the match arm that builds `variant` from it.
fn variant_parts(
    name: &Ident,
    kind: &Ident,
    variant: &Variant,
) -> Result<(TokenStream2, TokenStream2)> {
    let fields_struct = format_ident!("__Fields{}", variant.ident);
    let ident = &variant.ident;

    match &variant.fields {
        Fields::Named(named) => {
            let definitions = named.named.iter().map(|field| {
                // only serde's: docs and other derives' attributes don't belong on the copy
                let attrs = field
                    .attrs
                    .iter()
                    .filter(|attr| attr.path().is_ident("serde"));
                let field_ident = &field.ident;
                let ty = &field.ty;

                quote! { #(#attrs)* #field_ident: #ty }
            });
            let idents: Vec<_> = named.named.iter().map(|field| &field.ident).collect();

            Ok((
                quote! { struct #fields_struct { #(#definitions,)* } },
                quote! {
                    __Kind::#kind => {
                        let #fields_struct { #(#idents),* } =
                            <#fields_struct as ::serde::Deserialize>::deserialize(__fields)?;
                        ::core::result::Result::Ok(#name::#ident { #(#idents),* })
                    }
                },
            ))
        }
        // an empty struct still reads the object to its end, skipping every key
        Fields::Unit => Ok((
            quote! { struct #fields_struct {} },
            quote! {
                __Kind::#kind => {
                    let #fields_struct {} =
                        <#fields_struct as ::serde::Deserialize>::deserialize(__fields)?;
                    ::core::result::Result::Ok(#name::#ident)
                }
            },
        )),
        Fields::Unnamed(_) => Err(Error::new_spanned(
            variant,
            "DeserializeTagFirst supports only unit variants and variants with named fields",
        )),
    }
}

/// `__IsTag`, which reads a key and tells whether it's `tag`.
fn is_tag(tag: &str) -> TokenStream2 {
    quote! {
    /// Whether a key is the tag, read without allocating.
    struct __IsTag(bool);

    impl<'de> ::serde::Deserialize<'de> for __IsTag {
        fn deserialize<__D>(__deserializer: __D) -> ::core::result::Result<Self, __D::Error>
        where
            __D: ::serde::Deserializer<'de>,
        {
            struct __KeyVisitor;

            impl ::serde::de::Visitor<'_> for __KeyVisitor {
                type Value = bool;

                fn expecting(
                    &self,
                    __f: &mut ::core::fmt::Formatter<'_>,
                ) -> ::core::fmt::Result {
                    __f.write_str("a key")
                }

                fn visit_str<__E>(self, __key: &str) -> ::core::result::Result<bool, __E> {
                    ::core::result::Result::Ok(__key == #tag)
                }

                fn visit_bytes<__E>(self, __key: &[u8]) -> ::core::result::Result<bool, __E> {
                    ::core::result::Result::Ok(__key == #tag.as_bytes())
                }
            }

            __deserializer.deserialize_identifier(__KeyVisitor).map(__IsTag)
        }
    }
    }
}

/// The enum's `#[serde(...)]` attributes.
struct EnumAttrs {
    tag: String,
    rename_all: Option<RenameRule>,
}

impl EnumAttrs {
    fn parse(attrs: &[Attribute], ident: &Ident) -> Result<Self> {
        let mut tag = None;
        let mut rename_all = None;

        for attr in attrs.iter().filter(|attr| attr.path().is_ident("serde")) {
            attr.parse_nested_meta(|meta| {
                if meta.path.is_ident("tag") {
                    tag = Some(meta.value()?.parse::<LitStr>()?.value());
                } else if meta.path.is_ident("rename_all") {
                    let rule = meta.value()?.parse::<LitStr>()?;
                    rename_all = Some(RenameRule::parse(&rule)?);
                } else {
                    return Err(meta.error("DeserializeTagFirst doesn't support this attribute"));
                }

                Ok(())
            })?;
        }

        let tag = tag.ok_or_else(|| {
            Error::new_spanned(ident, "DeserializeTagFirst needs `#[serde(tag = \"...\")]`")
        })?;

        Ok(Self { tag, rename_all })
    }
}

/// The tag's value for `variant`: its `rename`, or its name under the enum's `rename_all`.
fn tag_value(variant: &Variant, rename_all: Option<RenameRule>) -> Result<String> {
    let mut rename = None;

    for attr in variant
        .attrs
        .iter()
        .filter(|attr| attr.path().is_ident("serde"))
    {
        attr.parse_nested_meta(|meta| {
            if meta.path.is_ident("rename") {
                rename = Some(meta.value()?.parse::<LitStr>()?.value());
                Ok(())
            } else {
                Err(meta.error("DeserializeTagFirst doesn't support this attribute"))
            }
        })?;
    }

    let name = variant.ident.to_string();

    Ok(rename.unwrap_or_else(|| rename_all.map_or_else(|| name.clone(), |rule| rule.apply(&name))))
}

/// serde's `rename_all` rules, applied to a variant's `PascalCase` name.
#[derive(Clone, Copy)]
enum RenameRule {
    Lower,
    Upper,
    Pascal,
    Camel,
    Snake,
    ScreamingSnake,
    Kebab,
    ScreamingKebab,
}

impl RenameRule {
    fn parse(rule: &LitStr) -> Result<Self> {
        Ok(match rule.value().as_str() {
            "lowercase" => Self::Lower,
            "UPPERCASE" => Self::Upper,
            "PascalCase" => Self::Pascal,
            "camelCase" => Self::Camel,
            "snake_case" => Self::Snake,
            "SCREAMING_SNAKE_CASE" => Self::ScreamingSnake,
            "kebab-case" => Self::Kebab,
            "SCREAMING-KEBAB-CASE" => Self::ScreamingKebab,
            _ => return Err(Error::new_spanned(rule, "unknown rename rule")),
        })
    }

    fn apply(self, variant: &str) -> String {
        match self {
            Self::Lower => variant.to_ascii_lowercase(),
            Self::Upper => variant.to_ascii_uppercase(),
            Self::Pascal => variant.to_owned(),
            Self::Camel => {
                let mut chars = variant.chars();
                chars.next().map_or_else(String::new, |first| {
                    first.to_ascii_lowercase().to_string() + chars.as_str()
                })
            }
            Self::Snake => snake(variant, '_'),
            Self::ScreamingSnake => snake(variant, '_').to_ascii_uppercase(),
            Self::Kebab => snake(variant, '-'),
            Self::ScreamingKebab => snake(variant, '-').to_ascii_uppercase(),
        }
    }
}

/// `PascalCase` to lowercase words joined by `separator`, as serde splits them:
/// before every uppercase letter but the first.
fn snake(variant: &str, separator: char) -> String {
    let mut out = String::with_capacity(variant.len() + 4);

    for (i, ch) in variant.char_indices() {
        if i > 0 && ch.is_ascii_uppercase() {
            out.push(separator);
        }

        out.push(ch.to_ascii_lowercase());
    }

    out
}
