//! Extensions made from an interface alone, for tests: one can be had for
//! every version, without a compiler and without the crate that version needs.

use anyhow::{Context as _, Result};
use wasm_encoder::{
    CodeSection, ConstExpr, CustomSection, Encode as _, EntityType, ExportKind, ExportSection,
    Function, FunctionSection, GlobalSection, GlobalType, ImportSection, Instruction,
    MemorySection, MemoryType, Module, TypeSection, ValType,
};
use wit_component::{ComponentEncoder, StringEncoding, embed_component_metadata};
use wit_parser::{
    LiftLowerAbi, ManglingAndAbi, Resolve, ResourceIntrinsic, WasmExport, WasmExportKind,
    WasmImport, WorldItem, WorldKey, abi::WasmType,
};

/// What the extension does when asked to draw.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum DrawBehavior {
    Answer,
    Crash,
    Hang,
}

/// Every function returns zeros: an `ok` of an empty string, list or tree.
const ANSWER_ADDRESS: i32 = 16;
/// Where arguments are written. Far from the answer, which has to stay zeros.
const ARGUMENT_ADDRESS: i32 = 4096;

const MANGLING: ManglingAndAbi = ManglingAndAbi::Legacy(LiftLowerAbi::Sync);

/// An extension with the interface of `version`, marked as built for `claimed`.
pub fn build(version: &str, claimed: &str, draw: DrawBehavior) -> Result<Vec<u8>> {
    let mut resolve = Resolve::default();
    let directory = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../extension_api/wit")
        .join(format!("since_v{version}"));
    let (package, _) = resolve.push_dir(&directory)?;
    let world = resolve.select_world(package, Some("extension"))?;

    let mut types = TypeSection::new();
    let mut imports = ImportSection::new();
    let mut functions = FunctionSection::new();
    let mut exports = ExportSection::new();
    let mut code = CodeSection::new();
    let mut function_count = 0;

    let mut import = |interface: Option<&WorldKey>, function: &wit_parser::Function| {
        let signature = resolve.wasm_signature(MANGLING.import_variant(), function);
        types.ty().function(
            signature.params.iter().map(value_type),
            signature.results.iter().map(value_type),
        );
        let (module, name) = resolve.wasm_import_name(
            MANGLING,
            WasmImport::Func {
                interface,
                func: function,
            },
        );
        imports.import(&module, &name, EntityType::Function(function_count));
        function_count += 1;
    };
    for (name, item) in &resolve.worlds[world].imports {
        match item {
            WorldItem::Function(function) => import(None, function),
            WorldItem::Interface { id, .. } => {
                for function in resolve.interfaces[*id].functions.values() {
                    import(Some(name), function);
                }
            }
            WorldItem::Type(_) => {}
        }
    }

    // A drawing function is lent the storage and has to give it back.
    let mut drop_storage = None;
    if let Some(WorldItem::Type(storage)) = resolve.worlds[world]
        .imports
        .get(&WorldKey::Name("project-storage".into()))
    {
        types.ty().function([ValType::I32], []);
        let (module, name) = resolve.wasm_import_name(
            MANGLING,
            WasmImport::ResourceIntrinsic {
                interface: None,
                resource: *storage,
                intrinsic: ResourceIntrinsic::ImportedDrop,
            },
        );
        imports.import(&module, &name, EntityType::Function(function_count));
        drop_storage = Some(function_count);
        function_count += 1;
    }

    for item in resolve.worlds[world].exports.values() {
        let WorldItem::Function(function) = item else {
            continue;
        };
        let signature = resolve.wasm_signature(MANGLING.export_variant(), function);
        types.ty().function(
            signature.params.iter().map(value_type),
            signature.results.iter().map(value_type),
        );
        functions.function(function_count);
        let name = resolve.wasm_export_name(
            MANGLING,
            WasmExport::Func {
                interface: None,
                func: function,
                kind: WasmExportKind::Normal,
            },
        );
        exports.export(&name, ExportKind::Func, function_count);
        function_count += 1;

        let mut body = Function::new([]);
        let draws = function.name.starts_with("draw-");
        match draw {
            DrawBehavior::Crash if draws => {
                body.instruction(&Instruction::Unreachable);
            }
            DrawBehavior::Hang if draws => {
                body.instruction(&Instruction::Loop(wasm_encoder::BlockType::Empty));
                body.instruction(&Instruction::Br(0));
                body.instruction(&Instruction::End);
                body.instruction(&Instruction::Unreachable);
            }
            _ => {
                if let Some(drop_storage) = drop_storage.filter(|_| draws) {
                    // Where a drawing function has so many arguments that they
                    // are passed in memory, no test asks it to answer.
                    let storage = signature.params.len().saturating_sub(1) as u32;
                    body.instruction(&Instruction::LocalGet(storage));
                    body.instruction(&Instruction::Call(drop_storage));
                }
                for result in &signature.results {
                    body.instruction(&if signature.retptr {
                        Instruction::I32Const(ANSWER_ADDRESS)
                    } else {
                        zero(result)
                    });
                }
            }
        }
        body.instruction(&Instruction::End);
        code.function(&body);
    }

    // Hands out the argument area over and over: no test needs two calls'
    // arguments at once, but one call may bring several, so it moves along.
    types.ty().function([ValType::I32; 4], [ValType::I32]);
    functions.function(function_count);
    let mut realloc = Function::new([]);
    for instruction in [
        Instruction::GlobalGet(0),
        Instruction::GlobalGet(0),
        Instruction::LocalGet(3),
        Instruction::I32Add,
        Instruction::I32Const(7),
        Instruction::I32Add,
        Instruction::I32Const(-8),
        Instruction::I32And,
        Instruction::GlobalSet(0),
        Instruction::End,
    ] {
        realloc.instruction(&instruction);
    }
    code.function(&realloc);
    exports.export(
        &resolve.wasm_export_name(MANGLING, WasmExport::Realloc),
        ExportKind::Func,
        function_count,
    );
    exports.export(
        &resolve.wasm_export_name(MANGLING, WasmExport::Memory),
        ExportKind::Memory,
        0,
    );

    let mut memories = MemorySection::new();
    memories.memory(MemoryType {
        minimum: 1,
        maximum: None,
        memory64: false,
        shared: false,
        page_size_log2: None,
    });
    let mut globals = GlobalSection::new();
    globals.global(
        GlobalType {
            val_type: ValType::I32,
            mutable: true,
            shared: false,
        },
        &ConstExpr::i32_const(ARGUMENT_ADDRESS),
    );

    let mut module = Module::new();
    module
        .section(&types)
        .section(&imports)
        .section(&functions)
        .section(&memories)
        .section(&globals)
        .section(&exports)
        .section(&code);
    let mut module = module.finish();
    embed_component_metadata(&mut module, &resolve, world, StringEncoding::UTF8)?;
    let mut component = ComponentEncoder::default().module(&module)?.encode()?;

    let mut version_bytes = Vec::new();
    for part in claimed.split('.') {
        version_bytes.extend(part.parse::<u16>().context("version")?.to_be_bytes());
    }
    component.push(0);
    CustomSection {
        name: "zed:api-version".into(),
        data: (&version_bytes).into(),
    }
    .encode(&mut component);
    Ok(component)
}

fn value_type(ty: &WasmType) -> ValType {
    match ty {
        WasmType::I32 | WasmType::Pointer | WasmType::Length => ValType::I32,
        WasmType::I64 | WasmType::PointerOrI64 => ValType::I64,
        WasmType::F32 => ValType::F32,
        WasmType::F64 => ValType::F64,
    }
}

fn zero(ty: &WasmType) -> Instruction<'static> {
    match value_type(ty) {
        ValType::I64 => Instruction::I64Const(0),
        ValType::F32 => Instruction::F32Const(0.0),
        ValType::F64 => Instruction::F64Const(0.0),
        _ => Instruction::I32Const(0),
    }
}
