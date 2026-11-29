use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use proc_macro2::{Span, TokenStream};
use quote::quote;
use sha2::{Digest as _, Sha256};
use syn::parse::{Parse, ParseStream};
use syn::{Error, LitStr, Result, Token};

pub(super) struct Inputs {
    proto: LitStr,
    descriptor: LitStr,
    source: LitStr,
    regenerate: LitStr,
}

impl Parse for Inputs {
    fn parse(input: ParseStream<'_>) -> Result<Self> {
        let proto = input.parse()?;
        input.parse::<Token![,]>()?;
        let descriptor = input.parse()?;
        input.parse::<Token![,]>()?;
        let source = input.parse()?;
        input.parse::<Token![,]>()?;
        let regenerate = input.parse()?;
        if input.peek(Token![,]) {
            input.parse::<Token![,]>()?;
        }
        Ok(Self {
            proto,
            descriptor,
            source,
            regenerate,
        })
    }
}

pub(super) fn expand(inputs: Inputs) -> Result<TokenStream> {
    let root = std::env::var_os("CARGO_MANIFEST_DIR")
        .ok_or_else(|| Error::new(Span::call_site(), "CARGO_MANIFEST_DIR is not set"))?;
    let root = Path::new(&root);
    let Inputs {
        proto,
        descriptor,
        source,
        regenerate,
    } = inputs;
    let descriptor_manifest =
        LitStr::new(&format!("{}.sha256", descriptor.value()), descriptor.span());
    let source_manifest = LitStr::new(&format!("{}.sha256", source.value()), source.span());
    let descriptor_hashes = read(root, &descriptor_manifest, std::fs::read_to_string)?;
    let source_hashes = read(root, &source_manifest, std::fs::read_to_string)?;
    let proto_hash = hash(root, &proto)?;
    let descriptor_hash = hash(root, &descriptor)?;
    let source_hash = hash(root, &source)?;

    let descriptor_entry = |kind| {
        descriptor_hashes.lines().rev().find_map(|line| {
            let mut fields = line.split_whitespace();
            let name = fields.next()?;
            let hash = fields.next()?;
            (name == kind).then_some(hash)
        })
    };
    if descriptor_entry("proto") != Some(&proto_hash)
        || descriptor_entry("desc") != Some(&descriptor_hash)
    {
        return Err(Error::new(
            descriptor.span(),
            format!(
                "{} and {} do not match {}. Run `{}` and commit all three.",
                proto.value(),
                descriptor.value(),
                descriptor_manifest.value(),
                regenerate.value(),
            ),
        ));
    }

    if source_hashes
        .lines()
        .find_map(|line| line.strip_prefix("descriptor "))
        != Some(&descriptor_hash)
        || source_hashes
            .lines()
            .find_map(|line| line.strip_prefix("rust "))
            != Some(&source_hash)
    {
        return Err(Error::new(
            source.span(),
            format!(
                "{} has stale generated protobuf code. Run `cargo xt proto-codecs`.",
                source.value(),
            ),
        ));
    }

    let inputs = [
        proto,
        descriptor,
        source,
        descriptor_manifest,
        source_manifest,
    ];
    // Keep the files read by the macro in rustc's dependency info.
    Ok(quote! {
        const _: () = {
            #(let _ = include_bytes!(concat!(env!("CARGO_MANIFEST_DIR"), "/", #inputs));)*
        };
    })
}

fn read<T>(
    root: &Path,
    input: &LitStr,
    read_file: impl FnOnce(PathBuf) -> std::io::Result<T>,
) -> Result<T> {
    read_file(root.join(input.value()))
        .map_err(|error| Error::new(input.span(), format!("{}: {error}", input.value())))
}

fn hash(root: &Path, input: &LitStr) -> Result<String> {
    let bytes = read(root, input, std::fs::read)?;
    let mut hex = String::with_capacity(64);
    for byte in Sha256::digest(bytes) {
        write!(hex, "{byte:02x}").expect("writing to a String");
    }
    Ok(hex)
}
