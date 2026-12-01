use cordis_idl::{Document, MethodInfo, Result, ValueType};
use heck::ToSnakeCase;
use pulldown_cmark::{CodeBlockKind, Event as MdEvent, Parser as MdParser, Tag, TagEnd};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs, io,
    path::Path,
};
use syn::{
    Attribute, Block, Expr, FnArg, GenericArgument, Item, Lit, LitStr, Macro, Pat, PathArguments,
    ReturnType, Stmt, TraitItem, Type, TypeParamBound, punctuated::Punctuated, token::Comma,
};
use wit_parser::{Handle, Type as WitType, TypeDefKind, TypeId};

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
    param_names: Vec<String>,
    param_shapes: Vec<String>,
    return_shape: String,
}

#[derive(Serialize)]
struct EventSurface {
    sources: Vec<String>,
    kind: String,
    payload: String,
}

#[derive(Serialize)]
struct BuiltinSurface {
    sources: Vec<String>,
    methods: Vec<String>,
}

type Surface = BTreeMap<String, Operation>;
type EventMap = BTreeMap<String, EventSurface>;
type BuiltinMap = BTreeMap<String, BuiltinSurface>;

#[derive(Default, Deserialize)]
#[serde(default)]
struct WitCordisMetadata {
    event: Option<String>,
    kind: Option<String>,
}

fn record_operation(
    surface: &mut Surface,
    key: String,
    sources: &[String],
    asynchronous: bool,
    param_names: Vec<String>,
    param_shapes: Vec<String>,
    return_shape: String,
) -> Result<()> {
    let op = Operation {
        sources: sources.to_vec(),
        asynchronous,
        parameters: param_shapes.len(),
        param_names,
        param_shapes,
        return_shape,
    };
    if let Some(previous) = surface.insert(key.clone(), op) {
        return Err(format!("接口操作重复：{key}（{:?}，{sources:?}）", previous.sources).into());
    }
    Ok(())
}

fn record_event(
    events: &mut EventMap,
    key: String,
    sources: &[String],
    kind: String,
    payload: String,
) -> Result<()> {
    let entry = EventSurface {
        sources: sources.to_vec(),
        kind,
        payload,
    };
    if let Some(previous) = events.insert(key.clone(), entry) {
        return Err(format!("事件声明重复：{key}（{:?}，{sources:?}）", previous.sources).into());
    }
    Ok(())
}

fn record_builtin(
    builtins: &mut BuiltinMap,
    key: String,
    source: &str,
    methods: Vec<String>,
) -> Result<()> {
    let methods: Vec<String> = methods
        .into_iter()
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    if let Some(previous) = builtins.get_mut(&key) {
        if previous.methods != methods {
            return Err(format!(
                "内置服务注册方法不一致：{key}（{:?} vs {methods:?}）",
                previous.methods
            )
            .into());
        }
        if !previous.sources.iter().any(|s| s == source) {
            previous.sources.push(source.to_owned());
        }
        return Ok(());
    }
    builtins.insert(
        key,
        BuiltinSurface {
            sources: vec![source.to_owned()],
            methods,
        },
    );
    Ok(())
}

fn has_cfg_test(attrs: &[Attribute]) -> bool {
    attrs.iter().any(|attr| {
        if !attr.path().is_ident("cfg") {
            return false;
        }
        let mut is_test = false;
        let _ = attr.parse_nested_meta(|meta| {
            if meta.path.is_ident("test") {
                is_test = true;
            }
            Ok(())
        });
        is_test
    })
}

fn rust_param_name(pat: &Pat) -> String {
    match pat {
        Pat::Ident(ident) => ident.ident.to_string().trim_start_matches("r#").to_owned(),
        Pat::Type(typed) => rust_param_name(&typed.pat),
        Pat::Reference(reference) => rust_param_name(&reference.pat),
        _ => "_".to_owned(),
    }
}

fn rust_type_args(arguments: &PathArguments) -> Vec<&Type> {
    match arguments {
        PathArguments::AngleBracketed(angle) => angle
            .args
            .iter()
            .filter_map(|arg| match arg {
                GenericArgument::Type(ty) => Some(ty),
                _ => None,
            })
            .collect(),
        _ => Vec::new(),
    }
}

fn rust_type_shape(ty: &Type) -> String {
    match ty {
        Type::Group(group) => rust_type_shape(&group.elem),
        Type::Paren(paren) => rust_type_shape(&paren.elem),
        Type::Tuple(tuple) => {
            if tuple.elems.is_empty() {
                "unit".to_owned()
            } else {
                let parts: Vec<_> = tuple.elems.iter().map(rust_type_shape).collect();
                format!("tuple<{}>", parts.join(","))
            }
        }
        Type::Reference(reference) => {
            if let Type::Path(path) = reference.elem.as_ref()
                && path
                    .path
                    .segments
                    .last()
                    .is_some_and(|seg| seg.ident == "str")
            {
                return "string".to_owned();
            }
            if let Type::Slice(slice) = reference.elem.as_ref() {
                let inner = rust_type_shape(&slice.elem);
                return if inner == "u8" {
                    "bytes".to_owned()
                } else {
                    format!("list<{inner}>")
                };
            }
            rust_type_shape(&reference.elem)
        }
        Type::Slice(slice) => {
            let inner = rust_type_shape(&slice.elem);
            if inner == "u8" {
                "bytes".to_owned()
            } else {
                format!("list<{inner}>")
            }
        }
        Type::TraitObject(object) => {
            for bound in &object.bounds {
                if let TypeParamBound::Trait(trait_bound) = bound
                    && let Some(seg) = trait_bound.path.segments.last()
                {
                    return format!("resource:{}", seg.ident);
                }
            }
            "resource:unknown".to_owned()
        }
        Type::Path(path) => {
            let Some(seg) = path.path.segments.last() else {
                return "unknown".to_owned();
            };
            let ident = seg.ident.to_string();
            let args = rust_type_args(&seg.arguments);
            match ident.as_str() {
                "bool" | "u8" | "u16" | "u32" | "u64" | "i8" | "i16" | "i32" | "i64" | "f32"
                | "f64" | "char" | "usize" | "isize" => ident,
                "String" | "str" => "string".to_owned(),
                "Bytes" => "bytes".to_owned(),
                "Vec" if args.len() == 1 => {
                    let inner = rust_type_shape(args[0]);
                    if inner == "u8" {
                        "bytes".to_owned()
                    } else {
                        format!("list<{inner}>")
                    }
                }
                "Option" if args.len() == 1 => format!("option<{}>", rust_type_shape(args[0])),
                "BTreeMap" | "HashMap" if args.len() == 2 => {
                    format!(
                        "map<{},{}>",
                        rust_type_shape(args[0]),
                        rust_type_shape(args[1])
                    )
                }
                "Box" if args.len() == 1 => rust_type_shape(args[0]),
                "Service" | "BorrowedService" | "Scoped" if args.len() == 1 => {
                    rust_type_shape(args[0])
                }
                "Result" if args.len() == 1 => rust_type_shape(args[0]),
                "Result" if args.len() == 2 => {
                    format!(
                        "result<{},{}>",
                        rust_type_shape(args[0]),
                        rust_type_shape(args[1])
                    )
                }
                _ => format!("named:{ident}"),
            }
        }
        _ => "unknown".to_owned(),
    }
}

fn rust_return_shape(output: &ReturnType) -> String {
    match output {
        ReturnType::Default => "unit".to_owned(),
        ReturnType::Type(_, ty) => {
            if let Type::Path(path) = ty.as_ref()
                && let Some(seg) = path.path.segments.last()
                && seg.ident == "Result"
            {
                let args = rust_type_args(&seg.arguments);
                if let Some(ok) = args.first() {
                    return rust_type_shape(ok);
                }
            }
            rust_type_shape(ty)
        }
    }
}

fn resolve_wit_alias(document: &Document, mut id: TypeId) -> TypeId {
    while let TypeDefKind::Type(WitType::Id(original)) = document.resolve.types[id].kind {
        id = original;
    }
    id
}

fn wit_type_shape(document: &Document, ty: WitType) -> String {
    match ty {
        WitType::Bool => "bool".to_owned(),
        WitType::U8 => "u8".to_owned(),
        WitType::U16 => "u16".to_owned(),
        WitType::U32 => "u32".to_owned(),
        WitType::U64 => "u64".to_owned(),
        WitType::S8 => "i8".to_owned(),
        WitType::S16 => "i16".to_owned(),
        WitType::S32 => "i32".to_owned(),
        WitType::S64 => "i64".to_owned(),
        WitType::F32 => "f32".to_owned(),
        WitType::F64 => "f64".to_owned(),
        WitType::Char => "char".to_owned(),
        WitType::String => "string".to_owned(),
        WitType::ErrorContext => "error_context".to_owned(),
        WitType::Id(id) => match &document.resolve.types[id].kind {
            TypeDefKind::Type(inner) => wit_type_shape(document, *inner),
            TypeDefKind::List(WitType::U8) => "bytes".to_owned(),
            TypeDefKind::List(inner) => format!("list<{}>", wit_type_shape(document, *inner)),
            TypeDefKind::Option(inner) => format!("option<{}>", wit_type_shape(document, *inner)),
            TypeDefKind::Tuple(tuple) => {
                let parts: Vec<_> = tuple
                    .types
                    .iter()
                    .map(|item| wit_type_shape(document, *item))
                    .collect();
                format!("tuple<{}>", parts.join(","))
            }
            TypeDefKind::Map(key, value) => format!(
                "map<{},{}>",
                wit_type_shape(document, *key),
                wit_type_shape(document, *value)
            ),
            TypeDefKind::Result(result) => {
                let ok = result
                    .ok
                    .map(|t| wit_type_shape(document, t))
                    .unwrap_or_else(|| "unit".to_owned());
                let err = result
                    .err
                    .map(|t| wit_type_shape(document, t))
                    .unwrap_or_else(|| "unit".to_owned());
                format!("result<{ok},{err}>")
            }
            TypeDefKind::Handle(Handle::Own(res) | Handle::Borrow(res)) => {
                let target = resolve_wit_alias(document, *res);
                format!("resource:{}", document.types[&target].class)
            }
            TypeDefKind::Resource => format!("resource:{}", document.types[&id].class),
            TypeDefKind::Record(_)
            | TypeDefKind::Variant(_)
            | TypeDefKind::Enum(_)
            | TypeDefKind::Flags(_) => format!("named:{}", document.types[&id].class),
            TypeDefKind::Future(inner) => {
                let payload = inner
                    .map(|t| wit_type_shape(document, t))
                    .unwrap_or_else(|| "unit".to_owned());
                format!("future<{payload}>")
            }
            TypeDefKind::Stream(inner) => {
                let payload = inner
                    .map(|t| wit_type_shape(document, t))
                    .unwrap_or_else(|| "unit".to_owned());
                format!("stream<{payload}>")
            }
            TypeDefKind::FixedLengthList(inner, size) => {
                format!("array<{};{size}>", wit_type_shape(document, *inner))
            }
            TypeDefKind::Unknown => "unknown".to_owned(),
        },
    }
}

fn wit_value_shape(document: &Document, value: &ValueType) -> String {
    match value {
        ValueType::Unit => "unit".to_owned(),
        ValueType::Wit(ty) => wit_type_shape(document, *ty),
        ValueType::Option(inner) => format!("option<{}>", wit_value_shape(document, inner)),
    }
}

fn parse_wit_cordis_metadata(docs: Option<&str>) -> Result<WitCordisMetadata> {
    let mut active = false;
    let mut raw = String::new();
    let mut found = false;
    for event in MdParser::new(docs.unwrap_or_default()) {
        match event {
            MdEvent::Start(Tag::CodeBlock(CodeBlockKind::Fenced(lang)))
                if lang.as_ref() == "cordis" =>
            {
                active = true;
            }
            MdEvent::Text(text) if active => raw.push_str(&text),
            MdEvent::End(TagEnd::CodeBlock) if active => {
                active = false;
                found = true;
            }
            _ => {}
        }
    }
    if !found {
        return Ok(WitCordisMetadata::default());
    }
    Ok(toml::from_str(&raw)?)
}

fn rust_items(
    surface: &mut Surface,
    events: &mut EventMap,
    sources: &[String],
    items: &[Item],
) -> Result<()> {
    for item in items {
        match item {
            Item::Mod(module) => {
                if !has_cfg_test(&module.attrs)
                    && let Some((_, body)) = &module.content
                {
                    rust_items(surface, events, sources, body)?;
                }
            }
            Item::Trait(contract) if !has_cfg_test(&contract.attrs) => {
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
                            let mut param_names = Vec::new();
                            let mut param_shapes = Vec::new();
                            for arg in &sig.inputs {
                                if let FnArg::Typed(typed) = arg {
                                    param_names.push(rust_param_name(&typed.pat));
                                    param_shapes.push(rust_type_shape(&typed.ty));
                                }
                            }
                            record_operation(
                                surface,
                                format!("{name}@{version}/{}", sig.ident),
                                sources,
                                sig.asyncness.is_some(),
                                param_names,
                                param_shapes,
                                rust_return_shape(&sig.output),
                            )?;
                        }
                    }
                }
            }
            Item::Struct(structure) if !has_cfg_test(&structure.attrs) => {
                extract_event_attrs(
                    events,
                    sources,
                    &structure.attrs,
                    &structure.ident.to_string(),
                )?;
            }
            Item::Enum(enumeration) if !has_cfg_test(&enumeration.attrs) => {
                extract_event_attrs(
                    events,
                    sources,
                    &enumeration.attrs,
                    &enumeration.ident.to_string(),
                )?;
            }
            _ => {}
        }
    }
    Ok(())
}

fn extract_event_attrs(
    events: &mut EventMap,
    sources: &[String],
    attrs: &[Attribute],
    payload: &str,
) -> Result<()> {
    for attr in attrs {
        let last = attr.path().segments.last();
        if last.is_none_or(|s| s.ident != "event") {
            continue;
        }
        let mut name = None;
        let mut version = None;
        let mut kind = None;
        attr.parse_nested_meta(|meta| {
            let value = meta.value()?.parse::<LitStr>()?.value();
            if meta.path.is_ident("name") {
                name = Some(value);
            } else if meta.path.is_ident("version") {
                version = Some(value);
            } else if meta.path.is_ident("kind") {
                kind = Some(value);
            } else {
                return Err(meta.error("未知事件属性"));
            }
            Ok(())
        })?;
        let name = name.ok_or("事件名称缺失")?;
        let version = version.ok_or("事件版本缺失")?;
        let kind = kind.unwrap_or_else(|| "sync".to_owned());
        record_event(
            events,
            format!("{name}@{version}"),
            sources,
            kind,
            payload.to_owned(),
        )?;
    }
    Ok(())
}

fn str_literal(expr: &Expr) -> Option<String> {
    match expr {
        Expr::Lit(lit) => match &lit.lit {
            Lit::Str(s) => Some(s.value()),
            _ => None,
        },
        Expr::MethodCall(call)
            if matches!(
                call.method.to_string().as_str(),
                "into" | "to_owned" | "to_string"
            ) =>
        {
            str_literal(&call.receiver)
        }
        Expr::Reference(reference) => str_literal(&reference.expr),
        Expr::Paren(paren) => str_literal(&paren.expr),
        Expr::Group(group) => str_literal(&group.expr),
        _ => None,
    }
}

fn bool_literal(expr: &Expr, env: &BuiltinEnv) -> Option<bool> {
    match expr {
        Expr::Lit(lit) => match &lit.lit {
            Lit::Bool(b) => Some(b.value()),
            _ => None,
        },
        Expr::Path(path) => path
            .path
            .get_ident()
            .and_then(|ident| env.bools.get(&ident.to_string()).copied()),
        Expr::Unary(unary) if matches!(unary.op, syn::UnOp::Not(_)) => {
            bool_literal(&unary.expr, env).map(|v| !v)
        }
        Expr::Paren(paren) => bool_literal(&paren.expr, env),
        Expr::Group(group) => bool_literal(&group.expr, env),
        _ => None,
    }
}

fn string_list_from_macro(mac: &Macro) -> Option<Vec<String>> {
    if !mac.path.is_ident("vec") {
        return None;
    }
    let elems: Punctuated<Expr, Comma> = mac
        .parse_body_with(Punctuated::<Expr, Comma>::parse_terminated)
        .ok()?;
    elems.iter().map(str_literal).collect()
}

#[derive(Clone, Default)]
struct BuiltinEnv {
    strings: BTreeMap<String, String>,
    bools: BTreeMap<String, bool>,
    lists: BTreeMap<String, Vec<String>>,
}

fn resolve_string(expr: &Expr, env: &BuiltinEnv) -> Option<String> {
    if let Some(value) = str_literal(expr) {
        return Some(value);
    }
    if let Expr::Path(path) = expr
        && let Some(ident) = path.path.get_ident()
    {
        return env.strings.get(&ident.to_string()).cloned();
    }
    None
}

fn resolve_string_list(
    expr: &Expr,
    consts: &BTreeMap<String, Vec<String>>,
    env: &BuiltinEnv,
) -> Option<Vec<String>> {
    match expr {
        Expr::Array(array) => array.elems.iter().map(str_literal).collect(),
        Expr::Reference(reference) => resolve_string_list(&reference.expr, consts, env),
        Expr::Index(index) => resolve_string_list(&index.expr, consts, env),
        Expr::Paren(paren) => resolve_string_list(&paren.expr, consts, env),
        Expr::Group(group) => resolve_string_list(&group.expr, consts, env),
        Expr::Macro(expr_macro) => string_list_from_macro(&expr_macro.mac),
        Expr::MethodCall(call) => {
            let method = call.method.to_string();
            if matches!(
                method.as_str(),
                "to_vec" | "into" | "clone" | "iter" | "map" | "collect"
            ) {
                resolve_string_list(&call.receiver, consts, env)
            } else {
                None
            }
        }
        Expr::Path(path) => {
            if let Some(ident) = path.path.get_ident()
                && let Some(values) = env.lists.get(&ident.to_string())
            {
                return Some(values.clone());
            }
            let key = path
                .path
                .segments
                .iter()
                .map(|s| s.ident.to_string())
                .collect::<Vec<_>>()
                .join("::");
            if let Some(values) = consts.get(&key) {
                return Some(values.clone());
            }
            path.path
                .segments
                .last()
                .and_then(|seg| consts.get(&seg.ident.to_string()))
                .cloned()
        }
        _ => None,
    }
}

fn collect_const_string_slices(
    items: &[Item],
    module_prefix: Option<&str>,
    consts: &mut BTreeMap<String, Vec<String>>,
) {
    let empty = BuiltinEnv::default();
    for item in items {
        match item {
            Item::Const(constant) if !has_cfg_test(&constant.attrs) => {
                if let Some(values) = resolve_string_list(&constant.expr, consts, &empty) {
                    let ident = constant.ident.to_string();
                    if let Some(prefix) = module_prefix {
                        consts.insert(format!("{prefix}::{ident}"), values.clone());
                    }
                    consts.insert(ident, values);
                }
            }
            Item::Mod(module) if !has_cfg_test(&module.attrs) => {
                if let Some((_, body)) = &module.content {
                    let name = module.ident.to_string();
                    collect_const_string_slices(body, Some(&name), consts);
                }
            }
            _ => {}
        }
    }
}

fn extract_builtins_from_block(
    block: &Block,
    source: &str,
    consts: &BTreeMap<String, Vec<String>>,
    env: &BuiltinEnv,
    builtins: &mut BuiltinMap,
) -> Result<()> {
    let mut local = env.clone();
    for stmt in &block.stmts {
        match stmt {
            Stmt::Local(decl) => {
                if let Some(init) = &decl.init {
                    extract_builtins_from_expr(&init.expr, source, consts, &mut local, builtins)?;
                    if let Some((_, diverge)) = &init.diverge {
                        extract_builtins_from_expr(diverge, source, consts, &mut local, builtins)?;
                    }
                    let name = rust_param_name(&decl.pat);
                    if name != "_" {
                        if let Some(list) = resolve_string_list(&init.expr, consts, &local) {
                            local.lists.insert(name.clone(), list);
                        } else if let Some(value) = resolve_string(&init.expr, &local) {
                            local.strings.insert(name.clone(), value);
                        } else if let Some(flag) = bool_literal(&init.expr, &local) {
                            local.bools.insert(name, flag);
                        }
                    }
                }
            }
            Stmt::Expr(expr, _) => {
                extract_builtins_from_expr(expr, source, consts, &mut local, builtins)?;
            }
            Stmt::Item(item) => {
                extract_builtins_from_item(item, source, consts, builtins)?;
            }
            Stmt::Macro(_) => {}
        }
    }
    Ok(())
}

fn extract_builtins_from_expr(
    expr: &Expr,
    source: &str,
    consts: &BTreeMap<String, Vec<String>>,
    env: &mut BuiltinEnv,
    builtins: &mut BuiltinMap,
) -> Result<()> {
    match expr {
        Expr::MethodCall(call) => {
            extract_builtins_from_expr(&call.receiver, source, consts, env, builtins)?;
            for arg in &call.args {
                extract_builtins_from_expr(arg, source, consts, env, builtins)?;
            }
            let method_name = call.method.to_string();
            if method_name == "push"
                && call.args.len() == 1
                && let Expr::Path(path) = call.receiver.as_ref()
                && let Some(ident) = path.path.get_ident()
                && let Some(value) = resolve_string(&call.args[0], env)
                && let Some(list) = env.lists.get_mut(&ident.to_string())
            {
                list.push(value);
                return Ok(());
            }
            if method_name == "provide_builtin" || method_name == "provide_builtin_in" {
                let (iface_idx, methods_idx) = if method_name == "provide_builtin" {
                    (0, 1)
                } else {
                    (1, 2)
                };
                if call.args.len() <= methods_idx {
                    return Err(format!("{source}: {method_name} 参数不足").into());
                }
                let iface = resolve_string(&call.args[iface_idx], env)
                    .ok_or_else(|| format!("{source}: 无法静态解析 {method_name} 的接口名称"))?;
                let methods = resolve_string_list(&call.args[methods_idx], consts, env)
                    .ok_or_else(|| {
                        format!("{source}: 无法静态解析 {method_name}({iface}) 的方法列表")
                    })?;
                record_builtin(builtins, iface, source, methods)?;
            }
        }
        Expr::ForLoop(for_loop) => {
            if let Expr::Array(array) = for_loop.expr.as_ref()
                && let Pat::Tuple(pat_tuple) = for_loop.pat.as_ref()
            {
                let mut matched_all = true;
                for elem in &array.elems {
                    if let Expr::Tuple(val_tuple) = elem
                        && val_tuple.elems.len() == pat_tuple.elems.len()
                    {
                        let mut iter_env = env.clone();
                        for (pat, val) in pat_tuple.elems.iter().zip(val_tuple.elems.iter()) {
                            let name = rust_param_name(pat);
                            if name == "_" {
                                continue;
                            }
                            if let Some(s) = resolve_string(val, &iter_env) {
                                iter_env.strings.insert(name, s);
                            } else if let Some(b) = bool_literal(val, &iter_env) {
                                iter_env.bools.insert(name, b);
                            } else if let Some(list) = resolve_string_list(val, consts, &iter_env) {
                                iter_env.lists.insert(name, list);
                            }
                        }
                        extract_builtins_from_block(
                            &for_loop.body,
                            source,
                            consts,
                            &iter_env,
                            builtins,
                        )?;
                    } else {
                        matched_all = false;
                        break;
                    }
                }
                if matched_all {
                    return Ok(());
                }
            }
            extract_builtins_from_expr(&for_loop.expr, source, consts, env, builtins)?;
            extract_builtins_from_block(&for_loop.body, source, consts, env, builtins)?;
        }
        Expr::If(expr_if) => {
            extract_builtins_from_expr(&expr_if.cond, source, consts, env, builtins)?;
            if let Some(flag) = bool_literal(&expr_if.cond, env) {
                if flag {
                    for stmt in &expr_if.then_branch.stmts {
                        if let Stmt::Expr(e, _) = stmt {
                            extract_builtins_from_expr(e, source, consts, env, builtins)?;
                        }
                    }
                } else if let Some((_, else_branch)) = &expr_if.else_branch {
                    extract_builtins_from_expr(else_branch, source, consts, env, builtins)?;
                }
            } else {
                extract_builtins_from_block(&expr_if.then_branch, source, consts, env, builtins)?;
                if let Some((_, else_branch)) = &expr_if.else_branch {
                    extract_builtins_from_expr(else_branch, source, consts, env, builtins)?;
                }
            }
        }
        Expr::Block(expr_block) => {
            extract_builtins_from_block(&expr_block.block, source, consts, env, builtins)?;
        }
        Expr::Async(expr_async) => {
            extract_builtins_from_block(&expr_async.block, source, consts, env, builtins)?;
        }
        Expr::Closure(closure) => {
            extract_builtins_from_expr(&closure.body, source, consts, env, builtins)?;
        }
        Expr::Call(call) => {
            extract_builtins_from_expr(&call.func, source, consts, env, builtins)?;
            for arg in &call.args {
                extract_builtins_from_expr(arg, source, consts, env, builtins)?;
            }
        }
        Expr::Match(expr_match) => {
            extract_builtins_from_expr(&expr_match.expr, source, consts, env, builtins)?;
            for arm in &expr_match.arms {
                extract_builtins_from_expr(&arm.body, source, consts, env, builtins)?;
            }
        }
        Expr::Loop(expr_loop) => {
            extract_builtins_from_block(&expr_loop.body, source, consts, env, builtins)?;
        }
        Expr::While(expr_while) => {
            extract_builtins_from_expr(&expr_while.cond, source, consts, env, builtins)?;
            extract_builtins_from_block(&expr_while.body, source, consts, env, builtins)?;
        }
        Expr::Try(expr_try) => {
            extract_builtins_from_expr(&expr_try.expr, source, consts, env, builtins)?;
        }
        Expr::Await(expr_await) => {
            extract_builtins_from_expr(&expr_await.base, source, consts, env, builtins)?;
        }
        Expr::Paren(paren) => {
            extract_builtins_from_expr(&paren.expr, source, consts, env, builtins)?;
        }
        Expr::Group(group) => {
            extract_builtins_from_expr(&group.expr, source, consts, env, builtins)?;
        }
        Expr::Reference(reference) => {
            extract_builtins_from_expr(&reference.expr, source, consts, env, builtins)?;
        }
        Expr::Unary(unary) => {
            extract_builtins_from_expr(&unary.expr, source, consts, env, builtins)?;
        }
        Expr::Binary(binary) => {
            extract_builtins_from_expr(&binary.left, source, consts, env, builtins)?;
            extract_builtins_from_expr(&binary.right, source, consts, env, builtins)?;
        }
        Expr::Assign(assign) => {
            extract_builtins_from_expr(&assign.left, source, consts, env, builtins)?;
            extract_builtins_from_expr(&assign.right, source, consts, env, builtins)?;
        }
        Expr::Return(ret) => {
            if let Some(inner) = &ret.expr {
                extract_builtins_from_expr(inner, source, consts, env, builtins)?;
            }
        }
        Expr::Let(expr_let) => {
            extract_builtins_from_expr(&expr_let.expr, source, consts, env, builtins)?;
        }
        Expr::Tuple(tuple) => {
            for elem in &tuple.elems {
                extract_builtins_from_expr(elem, source, consts, env, builtins)?;
            }
        }
        Expr::Array(array) => {
            for elem in &array.elems {
                extract_builtins_from_expr(elem, source, consts, env, builtins)?;
            }
        }
        Expr::Struct(expr_struct) => {
            for field in &expr_struct.fields {
                extract_builtins_from_expr(&field.expr, source, consts, env, builtins)?;
            }
            if let Some(rest) = &expr_struct.rest {
                extract_builtins_from_expr(rest, source, consts, env, builtins)?;
            }
        }
        Expr::Field(field) => {
            extract_builtins_from_expr(&field.base, source, consts, env, builtins)?;
        }
        Expr::Index(index) => {
            extract_builtins_from_expr(&index.expr, source, consts, env, builtins)?;
            extract_builtins_from_expr(&index.index, source, consts, env, builtins)?;
        }
        Expr::Cast(cast) => {
            extract_builtins_from_expr(&cast.expr, source, consts, env, builtins)?;
        }
        Expr::TryBlock(try_block) => {
            extract_builtins_from_block(&try_block.block, source, consts, env, builtins)?;
        }
        Expr::Unsafe(expr_unsafe) => {
            extract_builtins_from_block(&expr_unsafe.block, source, consts, env, builtins)?;
        }
        _ => {}
    }
    Ok(())
}

fn extract_builtins_from_item(
    item: &Item,
    source: &str,
    consts: &BTreeMap<String, Vec<String>>,
    builtins: &mut BuiltinMap,
) -> Result<()> {
    let empty = BuiltinEnv::default();
    match item {
        Item::Mod(module) if !has_cfg_test(&module.attrs) => {
            if let Some((_, body)) = &module.content {
                for inner in body {
                    extract_builtins_from_item(inner, source, consts, builtins)?;
                }
            }
        }
        Item::Fn(func) if !has_cfg_test(&func.attrs) => {
            if func.sig.ident == "provide_builtin" || func.sig.ident == "provide_builtin_in" {
                return Ok(());
            }
            extract_builtins_from_block(&func.block, source, consts, &empty, builtins)?;
        }
        Item::Impl(item_impl) if !has_cfg_test(&item_impl.attrs) => {
            for member in &item_impl.items {
                if let syn::ImplItem::Fn(method) = member
                    && !has_cfg_test(&method.attrs)
                {
                    if method.sig.ident == "provide_builtin"
                        || method.sig.ident == "provide_builtin_in"
                    {
                        continue;
                    }
                    extract_builtins_from_block(&method.block, source, consts, &empty, builtins)?;
                }
            }
        }
        _ => {}
    }
    Ok(())
}

fn wit_methods(
    document: &Document,
    surface: &mut Surface,
    sources: &[String],
    name: &str,
    version: &str,
    methods: &[MethodInfo],
) -> Result<()> {
    for method in methods {
        let param_names: Vec<String> = method
            .params
            .iter()
            .map(|p| p.name.to_snake_case())
            .collect();
        let param_shapes: Vec<String> = method
            .params
            .iter()
            .map(|p| wit_value_shape(document, &p.ty))
            .collect();
        let return_shape = wit_value_shape(document, &method.result);
        record_operation(
            surface,
            format!("{name}@{version}/{}", method.rust),
            sources,
            method.asynchronous,
            param_names,
            param_shapes,
            return_shape,
        )?;
    }
    Ok(())
}

fn main() -> Result<()> {
    let files: Files = serde_json::from_reader(io::stdin().lock())?;
    let mut native = Surface::new();
    let mut wit = Surface::new();
    let mut native_events = EventMap::new();
    let mut wit_events = EventMap::new();
    let mut builtins = BuiltinMap::new();

    let mut parsed_rust = Vec::with_capacity(files.rust.len());
    let mut consts = BTreeMap::new();
    for path in files.rust {
        let source = fs::read_to_string(&path)?;
        let parsed = syn::parse_file(&source)?;
        let stem = Path::new(&path)
            .file_stem()
            .and_then(|s| s.to_str())
            .map(str::to_owned);
        collect_const_string_slices(&parsed.items, stem.as_deref(), &mut consts);
        parsed_rust.push((path, parsed));
    }

    for (path, parsed) in &parsed_rust {
        rust_items(
            &mut native,
            &mut native_events,
            std::slice::from_ref(path),
            &parsed.items,
        )?;
        for item in &parsed.items {
            extract_builtins_from_item(item, path, &consts, &mut builtins)?;
        }
    }

    for (directory, sources) in files.wit {
        let document = Document::load(Path::new(&directory), &[])
            .map_err(|e| format!("{directory}: {e:#}"))?;
        for iface in document.root_interfaces() {
            wit_methods(
                &document,
                &mut wit,
                &sources,
                &iface.name,
                &iface.version,
                &iface.methods,
            )?;
            for resource in &iface.resources {
                wit_methods(
                    &document,
                    &mut wit,
                    &sources,
                    &resource.name,
                    &iface.version,
                    &resource.methods,
                )?;
            }
            for type_id in document.resolve.interfaces[iface.id].types.values() {
                let def = &document.resolve.types[*type_id];
                let meta = parse_wit_cordis_metadata(def.docs.contents.as_deref())?;
                if let Some(event_name) = meta.event {
                    let kind = meta.kind.unwrap_or_else(|| "sync".to_owned());
                    let payload = document.types[type_id].class.clone();
                    record_event(
                        &mut wit_events,
                        format!("{event_name}@{}", iface.version),
                        &sources,
                        kind,
                        payload,
                    )?;
                }
            }
        }
    }

    serde_json::to_writer(
        io::stdout().lock(),
        &serde_json::json!({
            "native": native,
            "wit": wit,
            "native_events": native_events,
            "wit_events": wit_events,
            "builtins": builtins,
        }),
    )?;
    Ok(())
}
