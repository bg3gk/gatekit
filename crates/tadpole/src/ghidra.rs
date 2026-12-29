//! Single-use JVM worker. All application logic lives in Rust. The JDK and
//! Ghidra supply their published APIs and remain unmodified on disk.
use gatekit_tadpole::{
    Result,
    decompiler::{self, DecompileRequest, Markup},
    error,
};
use jni::{
    Env, InitArgsBuilder, JavaVM, jni_sig, jni_str,
    objects::{
        JList, JObject, JString,
        JValue::{Bool, Int, Long, Object},
    },
};
use std::{
    fs::File,
    io::{self, Write},
};

// The descriptors are checked by jni-rs at compile time. No cached pointers or
// unchecked calls cross the boundary. Local references last for one request.
macro_rules! call {
    ($env:ident, $target:expr, $name:literal, $sig:literal $(, $arg:expr)* $(,)?) => {
        $env.call_method($target,jni_str!($name),jni_sig!($sig),&[$($arg),*])?
    };
}
macro_rules! static_call {
    ($env:ident, $class:literal, $name:literal, $sig:literal $(, $arg:expr)* $(,)?) => {
        $env.call_static_method(jni_str!($class),jni_str!($name),jni_sig!($sig),&[$($arg),*])?
    };
}
macro_rules! construct {
    ($env:ident, $class:literal, $sig:literal $(, $arg:expr)* $(,)?) => {
        $env.new_object(jni_str!($class),jni_sig!($sig),&[$($arg),*])?
    };
}

mod file_id;
mod markup;

pub fn run() -> Result<()> {
    let (r, hash, annotated, token): (DecompileRequest, String, bool, u64) =
        serde_json::from_reader(io::stdin().lock())?;
    let vm = decompiler::jvm(&r.java)?;
    let args = InitArgsBuilder::new()
        .option(format!("-Xmx{}m", r.heap_mb))
        .option("-Djava.awt.headless=true")
        .option("-XX:-UsePerfData")
        .option("-Djava.system.class.loader=ghidra.GhidraClassLoader")
        .option("-Djava.class.path=Ghidra/Framework/Utility/lib/Utility.jar")
        .option("-Dfile.encoding=UTF8")
        .build()?;
    let jvm = JavaVM::with_libjvm(args, || Ok(vm))?;
    let mut symbols = annotated.then(Markup::default);
    let code = jvm.attach_current_thread(|env| decompile(env, &r, &hash, symbols.as_mut()))?;
    if code.trim().is_empty() {
        return Err(error("Ghidra returned an empty decompilation"));
    }
    let reply = r
        .project_dir
        .join("tadpole-ghidra-runtime/temp")
        .join(format!("listing-{token:016x}.json"));
    let mut file = io::BufWriter::new(File::options().write(true).open(reply)?);
    serde_json::to_writer(&mut file, &(code, symbols))?;
    file.flush()?;
    Ok(())
}

fn decompile(
    env: &mut Env,
    r: &DecompileRequest,
    hash: &str,
    symbols: Option<&mut Markup>,
) -> Result<String> {
    env.ensure_local_capacity(64)?;
    // Use JNI strings instead of JVM launch options for non-ANSI paths.
    let cache = r.project_dir.join("tadpole-ghidra-runtime");
    for (key, dir) in [
        ("user.home", "settings"),
        ("java.io.tmpdir", "temp"),
        ("java.util.prefs.userRoot", "settings"),
        ("application.settingsdir", "settings"),
        ("application.cachedir", "cache"),
        ("application.tempdir", "temp"),
    ] {
        let name = env.new_string(key)?;
        let value = env.new_string(cache.join(dir).to_string_lossy())?;
        static_call!(
            env,
            "java/lang/System",
            "setProperty",
            "(Ljava/lang/String;Ljava/lang/String;)Ljava/lang/String;",
            Object(&name),
            Object(&value)
        );
    }
    file_id::install(env)?;
    static_call!(
        env,
        "ghidra/GhidraLauncher",
        "initializeGhidraEnvironment",
        "()Lghidra/GhidraApplicationLayout;"
    );
    let analyzer = static_call!(
        env,
        "ghidra/app/util/headless/HeadlessAnalyzer",
        "getInstance",
        "()Lghidra/app/util/headless/HeadlessAnalyzer;"
    )
    .l()?;
    let directory = env.new_string(r.project_dir.to_string_lossy())?;
    let name = env.new_string(&r.project)?;
    let root = env.new_string("/")?;
    let image = env.new_string(
        r.binary
            .file_name()
            .ok_or_else(|| error("Missing input name"))?
            .to_string_lossy(),
    )?;
    if !r.reuse {
        // GhidraProject.createProject deletes an existing project by name.
        // Use the headless importer's normal no-overwrite path instead.
        let options = call!(
            env,
            &analyzer,
            "getOptions",
            "()Lghidra/app/util/headless/HeadlessOptions;"
        )
        .l()?;
        call!(
            env,
            &options,
            "enableAnalysis",
            "(Z)V",
            Bool(r.function_size.is_none())
        );
        let path = env.new_string(r.binary.to_string_lossy())?;
        let file = construct!(env, "java/io/File", "(Ljava/lang/String;)V", Object(&path));
        let files = static_call!(
            env,
            "java/util/Collections",
            "singletonList",
            "(Ljava/lang/Object;)Ljava/util/List;",
            Object(&file)
        )
        .l()?;
        call!(
            env,
            &analyzer,
            "processLocal",
            "(Ljava/lang/String;Ljava/lang/String;Ljava/lang/String;Ljava/util/List;)V",
            Object(&directory),
            Object(&name),
            Object(&root),
            Object(&files)
        );
    }
    let project = static_call!(
        env,
        "ghidra/base/project/GhidraProject",
        "openProject",
        "(Ljava/lang/String;Ljava/lang/String;)Lghidra/base/project/GhidraProject;",
        Object(&directory),
        Object(&name)
    )
    .l()?;
    let result = (|| -> Result<String> {
        let program = call!(
            env,
            &project,
            "openProgram",
            "(Ljava/lang/String;Ljava/lang/String;Z)Lghidra/program/model/listing/Program;",
            Object(&root),
            Object(&image),
            Bool(false)
        )
        .l()?;
        let actual = call!(env, &program, "getExecutableSHA256", "()Ljava/lang/String;").l()?;
        if actual.is_null()
            || !env
                .cast_local::<JString>(actual)?
                .try_to_string(env)?
                .eq_ignore_ascii_case(hash)
        {
            return Err(error(
                "The Ghidra program belongs to a different input image",
            ));
        }
        let reanalyze = r.reuse && r.reanalyze && r.function_size.is_none();
        if reanalyze {
            static_call!(
                env,
                "ghidra/base/project/GhidraProject",
                "analyze",
                "(Lghidra/program/model/listing/Program;)V",
                Object(&program)
            );
        }
        let code = function(env, &program, r, symbols)?;
        if r.function_size.is_some() || reanalyze {
            call!(
                env,
                &project,
                "save",
                "(Lghidra/program/model/listing/Program;)V",
                Object(&program)
            );
        }
        Ok(code)
    })();
    // JNI cannot make further calls with an outstanding Java exception.
    let pending = env.exception_catch();
    call!(env, &project, "close", "()V");
    pending?;
    result
}

fn function(
    env: &mut Env,
    program: &JObject,
    r: &DecompileRequest,
    markup: Option<&mut Markup>,
) -> Result<String> {
    let api = construct!(
        env,
        "ghidra/program/flatapi/FlatProgramAPI",
        "(Lghidra/program/model/listing/Program;)V",
        Object(program)
    );
    let input = env.new_string(&r.address)?;
    // inspect_file passes a hexadecimal preferred VA. A same-spelled symbol
    // cannot redirect that request to a different entry in a reused project.
    let numeric = u64::from_str_radix(r.address.trim_start_matches("0x"), 16).ok();
    let address = if numeric.is_some() {
        call!(
            env,
            &api,
            "toAddr",
            "(Ljava/lang/String;)Lghidra/program/model/address/Address;",
            Object(&input)
        )
        .l()?
    } else {
        let symbols = call!(
            env,
            &api,
            "getGlobalFunctions",
            "(Ljava/lang/String;)Ljava/util/List;",
            Object(&input)
        )
        .l()?;
        let symbols = env.cast_local::<JList>(symbols)?;
        if symbols.size(env)? != 1 {
            return Err(error(
                "Expected one function symbol or a hexadecimal preferred VA",
            ));
        }
        let symbol = symbols.get(env, 0)?;
        call!(
            env,
            &symbol,
            "getEntryPoint",
            "()Lghidra/program/model/address/Address;"
        )
        .l()?
    };
    if address.is_null() {
        return Err(error("Unknown function or invalid preferred address"));
    }
    if let Some(expected) = numeric
        && call!(env, &address, "getOffset", "()J").j()? as u64 != expected
    {
        return Err(error("Ghidra did not resolve the requested preferred VA"));
    }
    let monitor = env
        .get_static_field(
            jni_str!("ghidra/util/task/TaskMonitor"),
            jni_str!("DUMMY"),
            jni_sig!("Lghidra/util/task/TaskMonitor;"),
        )?
        .l()?;
    if let Some(size) = r.function_size {
        if !(1..=1024 * 1024).contains(&size) {
            return Err(error("Invalid function length"));
        }
        let last = call!(
            env,
            &address,
            "addNoWrap",
            "(J)Lghidra/program/model/address/Address;",
            Long(size as i64 - 1)
        )
        .l()?;
        let range = construct!(
            env,
            "ghidra/program/model/address/AddressSet",
            "(Lghidra/program/model/address/Address;Lghidra/program/model/address/Address;)V",
            Object(&address),
            Object(&last)
        );
        let disassemble = construct!(
            env,
            "ghidra/app/cmd/disassemble/DisassembleCommand",
            "(Lghidra/program/model/address/Address;Lghidra/program/model/address/AddressSetView;Z)V",
            Object(&address),
            Object(&range),
            Bool(true)
        );
        call!(env, &disassemble, "enableCodeAnalysis", "(Z)V", Bool(false));
        call!(
            env,
            &disassemble,
            "applyTo",
            "(Lghidra/program/model/listing/Program;Lghidra/util/task/TaskMonitor;)Z",
            Object(program),
            Object(&monitor)
        );
        let source = env
            .get_static_field(
                jni_str!("ghidra/program/model/symbol/SourceType"),
                jni_str!("USER_DEFINED"),
                jni_sig!("Lghidra/program/model/symbol/SourceType;"),
            )?
            .l()?;
        let create = construct!(
            env,
            "ghidra/app/cmd/function/CreateFunctionCmd",
            "(Ljava/lang/String;Lghidra/program/model/address/Address;Lghidra/program/model/address/AddressSetView;Lghidra/program/model/symbol/SourceType;ZZ)V",
            Object(&JObject::null()),
            Object(&address),
            Object(&range),
            Object(&source),
            Bool(false),
            Bool(true)
        );
        if !call!(
            env,
            &create,
            "applyTo",
            "(Lghidra/program/model/listing/Program;Lghidra/util/task/TaskMonitor;)Z",
            Object(program),
            Object(&monitor)
        )
        .z()?
        {
            return Err(error("Ghidra could not define the requested function"));
        }
    }
    let function = call!(
        env,
        &api,
        "getFunctionContaining",
        "(Lghidra/program/model/address/Address;)Lghidra/program/model/listing/Function;",
        Object(&address)
    )
    .l()?;
    if function.is_null() {
        return Err(error(format!("No analyzed function at {}", r.address)));
    }
    if r.function_size.is_some() {
        let entry = call!(
            env,
            &function,
            "getEntryPoint",
            "()Lghidra/program/model/address/Address;"
        )
        .l()?;
        if !call!(
            env,
            &address,
            "equals",
            "(Ljava/lang/Object;)Z",
            Object(&entry)
        )
        .z()?
        {
            return Err(error(
                "Ghidra returned another entry for the requested range",
            ));
        }
    }
    let decompiler = construct!(env, "ghidra/app/decompiler/DecompInterface", "()V");
    let result = (|| -> Result<String> {
        if !call!(
            env,
            &decompiler,
            "openProgram",
            "(Lghidra/program/model/listing/Program;)Z",
            Object(program)
        )
        .z()?
        {
            let reason = call!(env, &decompiler, "getLastMessage", "()Ljava/lang/String;").l()?;
            return Err(error(
                env.cast_local::<JString>(reason)?.try_to_string(env)?,
            ));
        }
        let output=call!(env,&decompiler,"decompileFunction",
            "(Lghidra/program/model/listing/Function;ILghidra/util/task/TaskMonitor;)Lghidra/app/decompiler/DecompileResults;",
            Object(&function),Int(60),Object(&monitor)).l()?;
        if !call!(env, &output, "decompileCompleted", "()Z").z()? {
            let reason = call!(env, &output, "getErrorMessage", "()Ljava/lang/String;").l()?;
            return Err(error(
                env.cast_local::<JString>(reason)?.try_to_string(env)?,
            ));
        }
        let text = call!(
            env,
            &output,
            "getDecompiledFunction",
            "()Lghidra/app/decompiler/DecompiledFunction;"
        )
        .l()?;
        let code = call!(env, &text, "getC", "()Ljava/lang/String;").l()?;
        let code = env.cast_local::<JString>(code)?.try_to_string(env)?;
        if let Some(markup) = markup {
            markup::collect(env, program, &function, &output, &r.binary, &code, markup)?;
        }
        Ok(code)
    })();
    let pending = env.exception_catch();
    call!(env, &decompiler, "dispose", "()V");
    pending?;
    result
}
