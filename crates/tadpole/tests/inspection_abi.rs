//! Integration test of the shipped Windows DLL and its adjacent worker.
//! The test caller only uses the published C JSON interface.
use serde_json::{Value, json};
use std::{env, ffi::c_void, os::windows::ffi::OsStrExt, path::PathBuf, slice};
use windows_sys::Win32::System::LibraryLoader::{
    GetProcAddress, LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW,
};

#[repr(C)]
struct Buffer {
    data: *mut u8,
    len: usize,
}
type Handle = *mut c_void;
type New = unsafe extern "C" fn() -> Handle;
type Request = unsafe extern "C" fn(Handle, *const u8, usize) -> Buffer;
type Release = unsafe extern "C" fn(Buffer);
type Close = unsafe extern "C" fn(Handle);

#[test]
#[ignore = "Requires a built Tools directory and a selected PE, catalog, project and RVA"]
fn dll_inspection_returns_pseudocode_without_an_output_file() {
    let path = |name| PathBuf::from(env::var_os(name).expect(name));
    let tools = path("GATEKIT_INSPECTION_TOOLS").canonicalize().unwrap();
    let image = path("GATEKIT_INSPECTION_IMAGE");
    let catalog = path("GATEKIT_INSPECTION_CATALOG");
    let project = path("GATEKIT_INSPECTION_PROJECT");
    let rva = env::var("GATEKIT_INSPECTION_RVA").unwrap();
    let dll = tools.join("gatekit_tadpole.dll");
    assert!(tools.join("tadpole.exe").is_file() && dll.is_file());
    let wide: Vec<_> = dll.as_os_str().encode_wide().chain([0]).collect();
    // The caller selects the trusted build. Keep the module loaded throughout this test process.
    unsafe {
        let module = LoadLibraryExW(
            wide.as_ptr(),
            std::ptr::null_mut(),
            LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR | LOAD_LIBRARY_SEARCH_SYSTEM32,
        );
        assert!(!module.is_null(), "{}", std::io::Error::last_os_error());
        macro_rules! export {
            ($name:expr, $ty:ty) => {
                std::mem::transmute::<unsafe extern "system" fn() -> isize, $ty>(
                    GetProcAddress(module, $name.as_ptr().cast()).expect("Required Tadpole export"),
                )
            };
        }
        let abi = export!(c"tadpole_abi_version", unsafe extern "C" fn() -> u32);
        assert_eq!(abi(), 1);
        let session = export!(c"tadpole_session_new", New)();
        assert!(!session.is_null());
        let request = export!(c"tadpole_request", Request);
        let release = export!(c"tadpole_buffer_free", Release);
        let close = export!(c"tadpole_session_free", Close);
        let call = |value: Value| {
            let input = serde_json::to_vec(&value).unwrap();
            let answer = request(session, input.as_ptr(), input.len());
            assert!(!answer.data.is_null());
            let data: Value =
                serde_json::from_slice(slice::from_raw_parts(answer.data, answer.len)).unwrap();
            release(answer);
            assert_eq!(data["id"], value["id"]);
            assert_eq!(data["ok"], true, "{}", data["error"]);
            data
        };
        call(json!({"op":"candlekeep_open","id":1,"path":catalog}));
        let mut query = json!({"op":"inspect_file","id":2,"path":image,"rva":rva,"project_dir":project,"xrefs":true});
        if let Some(dependencies) = env::var_os("GATEKIT_TADPOLE_TOOLS") {
            let root = PathBuf::from(dependencies);
            query["java"] = json!(root.join("jdk/bin/java.exe"));
            query["installation"] = json!(root.join("ghidra"));
        }
        let data = call(query.clone());
        query["id"] = json!(4);
        query["view"] = json!("code");
        query["xrefs"] = json!(false);
        let named = call(query);
        let listing = &named["result"];
        assert_eq!(listing["sha256"], data["result"]["sha256"]);
        assert_eq!(listing["reused_project"], true);
        assert!(listing.get("assembly").is_none());
        let revision = listing["candlekeep"]["catalog_revision"].as_i64().unwrap();
        assert!(
            listing["text"]
                .as_str()
                .unwrap()
                .contains(&format!("Candlekeep catalog revision {revision}"))
        );
        let fields = call(json!({"op":"inspect_file","id":3,"path":image,"rva":rva,"view":"rust"}));
        assert_eq!(fields["result"]["sha256"], data["result"]["sha256"]);
        assert_eq!(fields["result"]["view"], "rust");
        assert!(
            fields["result"]["text"]
                .as_str()
                .unwrap()
                .contains("Rust-style memory")
        );
        assert!(fields["result"].get("code").is_none());
        close(session);
        let report = &data["result"];
        assert!(
            report["code"].as_str().is_some_and(|s| !s.is_empty()),
            "{}",
            report["warnings"]
        );
        assert!(report["assembly"].is_string() && report["xrefs"]["hits"].is_array());
        assert_eq!(report["sha256"], report["candlekeep"]["image_sha256"]);
        assert_eq!(report["rva"], report["candlekeep"]["entry_rva"]);
        assert!(report["candlekeep"]["catalog_revision"].is_i64());
        eprintln!(
            "RVA {rva}   {} UTF-8 bytes   {} us   {} exact symbol groups",
            report["code"].as_str().unwrap().len(),
            report["timing_us"]["total"],
            report["candlekeep"]["symbols"].as_array().unwrap().len()
        );
    }
}
