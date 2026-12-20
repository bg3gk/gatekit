//! Correlate Ghidra's own C listing with its typed tokens. Verify each
//! rendered span in order so repeated names, literals and comments cannot
//! cause a substitution at a different site.
use super::*;
use decompiler::{Reference, Role};
use gatekit_tadpole::file::{PeFile, PeInfo};
use std::path::Path;

struct Image {
    info: PeInfo,
    space: i32,
}

fn space(env: &mut Env, address: &JObject) -> Result<i32> {
    let space = call!(
        env,
        address,
        "getAddressSpace",
        "()Lghidra/program/model/address/AddressSpace;"
    )
    .l()?;
    Ok(call!(env, &space, "getSpaceID", "()I").i()?)
}

impl Image {
    fn rva(&self, env: &mut Env, address: &JObject) -> Result<Option<u32>> {
        if address.is_null() || space(env, address)? != self.space {
            return Ok(None);
        }
        let offset = call!(env, address, "getOffset", "()J").j()? as u64;
        Ok(offset
            .checked_sub(self.info.image_base)
            .filter(|rva| *rva < u64::from(self.info.image_size))
            .map(|rva| rva as u32))
    }
}

pub(super) fn collect(
    env: &mut Env,
    program: &JObject,
    function: &JObject,
    output: &JObject,
    binary: &Path,
    code: &str,
    markup: &mut Markup,
) -> Result<()> {
    let base = call!(
        env,
        program,
        "getImageBase",
        "()Lghidra/program/model/address/Address;"
    )
    .l()?;
    let image = Image {
        info: PeFile::open(binary)?.info,
        space: space(env, &base)?,
    };
    if image.rva(env, &base)? != Some(0) {
        return Err(error(
            "The Ghidra image base differs from the PE preferred address",
        ));
    }
    let entry = call!(
        env,
        function,
        "getEntryPoint",
        "()Lghidra/program/model/address/Address;"
    )
    .l()?;
    markup.entry = image
        .rva(env, &entry)?
        .ok_or_else(|| error("Function entry outside PE image"))?;
    // An unavailable token stream still permits the verified entry comment.
    match tokens(env, function, output, code, &image, markup.entry) {
        Ok(references) => markup.references = references,
        Err(e) => {
            let _ = env.exception_catch();
            markup.warning = Some(e.to_string());
        }
    }
    Ok(())
}

fn tokens(
    env: &mut Env,
    function: &JObject,
    output: &JObject,
    code: &str,
    image: &Image,
    entry: u32,
) -> Result<Vec<Reference>> {
    let tree = call!(
        env,
        output,
        "getCCodeMarkup",
        "()Lghidra/app/decompiler/ClangTokenGroup;"
    )
    .l()?;
    let high = call!(
        env,
        output,
        "getHighFunction",
        "()Lghidra/program/model/pcode/HighFunction;"
    )
    .l()?;
    let cleaner = construct!(
        env,
        "ghidra/program/model/symbol/IllegalCharCppTransformer",
        "()V"
    );
    let printer = construct!(
        env,
        "ghidra/app/decompiler/PrettyPrinter",
        "(Lghidra/program/model/listing/Function;Lghidra/app/decompiler/ClangTokenGroup;Lghidra/program/model/symbol/NameTransformer;)V",
        Object(function),
        Object(&tree),
        Object(&cleaner)
    );
    let lines = call!(env, &printer, "getLines", "()Ljava/util/List;").l()?;
    let lines = env.cast_local::<JList>(lines)?;
    let mut references = Vec::new();
    let mut offset = 0usize;
    let mismatch = || error("C text differs from Ghidra token rendering");
    for i in 0..lines.size(env)? {
        env.with_local_frame(8, |env| -> Result<()> {
            let line = lines.get(env, i)?;
            let indent = call!(env, &line, "getIndentString", "()Ljava/lang/String;").l()?;
            let indent = env.cast_local::<JString>(indent)?.try_to_string(env)?;
            if !code[offset..].starts_with(&indent) {
                return Err(mismatch());
            }
            offset += indent.len();
            for j in 0..call!(env, &line, "getNumTokens", "()I").i()? {
                env.with_local_frame(16, |env| -> Result<()> {
                    let token = call!(
                        env,
                        &line,
                        "getToken",
                        "(I)Lghidra/app/decompiler/ClangToken;",
                        Int(j)
                    )
                    .l()?;
                    let raw = call!(env, &token, "getText", "()Ljava/lang/String;").l()?;
                    let raw = env.cast_local::<JString>(raw)?;
                    let mut text = raw.try_to_string(env)?;
                    if !code[offset..].starts_with(&text) {
                        let fixed = call!(
                            env,
                            &cleaner,
                            "simplify",
                            "(Ljava/lang/String;)Ljava/lang/String;",
                            Object(&raw)
                        )
                        .l()?;
                        text = env.cast_local::<JString>(fixed)?.try_to_string(env)?;
                        if !code[offset..].starts_with(&text) {
                            return Err(mismatch());
                        }
                    }
                    let start = offset;
                    offset += text.len();
                    if offset > start
                        && let Some((role, rva)) = target(env, &token, &high, image, entry)?
                    {
                        references.push(Reference {
                            role,
                            rva,
                            span: start..offset,
                        });
                    }
                    Ok(())
                })?;
            }
            if code[offset..].starts_with('\r') {
                offset += 1;
            }
            if !code[offset..].starts_with('\n') {
                return Err(mismatch());
            }
            offset += 1;
            Ok(())
        })?;
    }
    if code.len() != offset {
        return Err(mismatch());
    }
    Ok(references)
}

// ClangToken.getMinAddress() is the instruction site, not the called
// function or data address. Do not follow thunks or indirect calls.
fn target(
    env: &mut Env,
    token: &JObject,
    high: &JObject,
    image: &Image,
    entry: u32,
) -> Result<Option<(Role, u32)>> {
    let (role, address) =
        if env.is_instance_of(token, jni_str!("ghidra/app/decompiler/ClangFuncNameToken"))? {
            let parent = call!(env, token, "Parent", "()Lghidra/app/decompiler/ClangNode;").l()?;
            if !parent.is_null()
                && env.is_instance_of(&parent, jni_str!("ghidra/app/decompiler/ClangFuncProto"))?
            {
                return Ok(Some((Role::Function, entry)));
            }
            let op = call!(
                env,
                token,
                "getPcodeOp",
                "()Lghidra/program/model/pcode/PcodeOp;"
            )
            .l()?;
            const CALL: i32 = 7;
            if op.is_null() || call!(env, &op, "getOpcode", "()I").i()? != CALL {
                return Ok(None);
            }
            let input = call!(
                env,
                &op,
                "getInput",
                "(I)Lghidra/program/model/pcode/Varnode;",
                Int(0)
            )
            .l()?;
            (
                Role::Function,
                call!(
                    env,
                    &input,
                    "getAddress",
                    "()Lghidra/program/model/address/Address;"
                )
                .l()?,
            )
        } else if env.is_instance_of(token, jni_str!("ghidra/app/decompiler/ClangVariableToken"))? {
            const CONST_COLOR: i32 = 5;
            if call!(env, token, "getSyntaxType", "()I").i()? == CONST_COLOR {
                return Ok(None);
            }
            let symbol = call!(
            env,
            token,
            "getHighSymbol",
            "(Lghidra/program/model/pcode/HighFunction;)Lghidra/program/model/pcode/HighSymbol;",
            Object(high)
        )
        .l()?;
            if symbol.is_null() || !call!(env, &symbol, "isGlobal", "()Z").z()? {
                return Ok(None);
            }
            let storage = call!(
                env,
                &symbol,
                "getStorage",
                "()Lghidra/program/model/listing/VariableStorage;"
            )
            .l()?;
            if storage.is_null()
                || !call!(env, &storage, "isMemoryStorage", "()Z").z()?
                || call!(env, &storage, "getVarnodeCount", "()I").i()? != 1
            {
                return Ok(None);
            }
            (
                Role::Global,
                call!(
                    env,
                    &storage,
                    "getMinAddress",
                    "()Lghidra/program/model/address/Address;"
                )
                .l()?,
            )
        } else {
            return Ok(None);
        };
    Ok(image.rva(env, &address)?.map(|rva| (role, rva)))
}
