//! Ghidra 12.2 binds a wildcard ServerSocket just to obtain a port for
//! FileIDFactory.createFileID(). Supply that one method in the worker's
//! class loader before Ghidra starts. Existing project IDs remain intact.
use jni::{
    Env, EnvUnowned, NativeMethod, jni_sig, jni_str,
    objects::{JClass, JClassLoader, JString},
};

extern "system" fn create<'a>(mut caller: EnvUnowned<'a>, _: JClass<'a>) -> JString<'a> {
    caller
        .with_env(|env| -> jni::errors::Result<_> {
            let uuid =
                static_call!(env, "java/util/UUID", "randomUUID", "()Ljava/util/UUID;").l()?;
            let text = call!(env, &uuid, "toString", "()Ljava/lang/String;").l()?;
            let id = env.cast_local::<JString>(text)?.try_to_string(env)?;
            env.new_string(id.replace('-', ""))
        })
        .resolve::<jni::errors::ThrowRuntimeExAndDefault>()
}

pub(super) fn install(env: &mut Env<'_>) -> jni::errors::Result<()> {
    let name = jni_str!("ghidra/framework/store/FileIDFactory");
    let method = jni_str!("createFileID");
    let sig = jni_str!("()Ljava/lang/String;");
    // JVM class declaration only. No Java bytecode, fields or constructor.
    // Constant pool: four UTF8 entries followed by this class and its parent.
    let mut class = b"\xca\xfe\xba\xbe\0\0\0\x34\0\x07".to_vec();
    for entry in [name, jni_str!("java/lang/Object"), method, sig] {
        let bytes = entry.to_bytes();
        class.push(1);
        class.extend_from_slice(&(bytes.len() as u16).to_be_bytes());
        class.extend_from_slice(bytes);
    }
    class.extend_from_slice(&[7, 0, 1, 7, 0, 2]);
    for word in [
        0x0031u16, 5, 6, 0, 0, 1, // public final, this, super, interfaces, fields, methods
        0x0109, 3, 4, 0, // public static native, name, descriptor, attributes
        0, // class attributes
    ] {
        class.extend_from_slice(&word.to_be_bytes());
    }
    let loader = JClassLoader::get_system_class_loader(env)?;
    let factory = env.define_class(Some(name), &loader, &class)?;
    // SAFETY: create takes the JNI environment and static class, has no
    // Java arguments and returns a String in the caller's local frame.
    unsafe {
        let binding = NativeMethod::from_raw_parts(method, sig, create as *mut _);
        env.register_native_methods(&factory, &[binding])
    }
}
