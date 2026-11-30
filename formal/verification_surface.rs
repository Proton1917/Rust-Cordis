use cordis_idl::{Document, MethodInfo, Result};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, fs, io, path::Path};
use syn::{FnArg, Item, LitStr, TraitItem};

#[derive(Deserialize)]
struct Files {
    rust: Vec<String>,
    wit: BTreeMap<String, Vec<String>>,
}

#[derive(Serialize)]
struct Operation {
    sources: Vec<String>,
    asynchronous: bool,
    parameters: usize,
}

type Surface = BTreeMap<String, Operation>;

fn record(
    surface: &mut Surface,
    key: String,
    sources: &[String],
    asynchronous: bool,
    parameters: usize,
) -> Result<()> {
    let op = Operation {
        sources: sources.to_vec(),
        asynchronous,
        parameters,
    };
    if let Some(previous) = surface.insert(key.clone(), op) {
        return Err(format!("接口操作重复：{key}（{:?}，{sources:?}）", previous.sources).into());
    }
    Ok(())
}

fn rust_items(surface: &mut Surface, sources: &[String], items: &[Item]) -> Result<()> {
    for item in items {
        if let Item::Mod(module) = item
            && let Some((_, body)) = &module.content
        {
            rust_items(surface, sources, body)?;
        }
        let Item::Trait(contract) = item else {
            continue;
        };
        for attr in &contract.attrs {
            let last = attr.path().segments.last();
            if last.is_none_or(|s| s.ident != "interface") {
                continue;
            }
            let mut name = None;
            let mut version = None;
            attr.parse_nested_meta(|meta| {
                let value = meta.value()?.parse::<LitStr>()?.value();
                if meta.path.is_ident("name") {
                    name = Some(value);
                } else if meta.path.is_ident("version") {
                    version = Some(value);
                } else {
                    return Err(meta.error("未知接口属性"));
                }
                Ok(())
            })?;
            let name = name.ok_or("接口名称缺失")?;
            let version = version.ok_or("接口版本缺失")?;
            for member in &contract.items {
                if let TraitItem::Fn(method) = member {
                    let sig = &method.sig;
                    let parameters = sig
                        .inputs
                        .iter()
                        .filter(|a| matches!(a, FnArg::Typed(_)))
                        .count();
                    record(
                        surface,
                        format!("{name}@{version}/{}", sig.ident),
                        sources,
                        sig.asyncness.is_some(),
                        parameters,
                    )?;
                }
            }
        }
    }
    Ok(())
}

fn wit_methods(
    surface: &mut Surface,
    sources: &[String],
    name: &str,
    version: &str,
    methods: &[MethodInfo],
) -> Result<()> {
    for method in methods {
        record(
            surface,
            format!("{name}@{version}/{}", method.rust),
            sources,
            method.asynchronous,
            method.params.len(),
        )?;
    }
    Ok(())
}

fn main() -> Result<()> {
    let files: Files = serde_json::from_reader(io::stdin().lock())?;
    let mut native = Surface::new();
    let mut wit = Surface::new();
    for path in files.rust {
        let source = fs::read_to_string(&path)?;
        rust_items(
            &mut native,
            std::slice::from_ref(&path),
            &syn::parse_file(&source)?.items,
        )?;
    }
    for (directory, sources) in files.wit {
        let document = Document::load(Path::new(&directory), &[])
            .map_err(|e| format!("{directory}: {e:#}"))?;
        for iface in document.root_interfaces() {
            wit_methods(
                &mut wit,
                &sources,
                &iface.name,
                &iface.version,
                &iface.methods,
            )?;
            for resource in &iface.resources {
                wit_methods(
                    &mut wit,
                    &sources,
                    &resource.name,
                    &iface.version,
                    &resource.methods,
                )?;
            }
        }
    }
    serde_json::to_writer(
        io::stdout().lock(),
        &serde_json::json!({"native":native,"wit":wit}),
    )?;
    Ok(())
}
