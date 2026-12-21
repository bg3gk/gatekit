//! Check the shipped declarations without compiling or running a client.
#![cfg(all(target_arch = "x86_64", target_env = "msvc"))]

use gatekit_sdk::{
    bindings::{Declaration as DeclarationRecord, *},
    exchange::*,
    fields::*,
    *,
};
use std::{
    alloc::Layout,
    collections::{BTreeMap, VecDeque},
    env,
    ffi::c_void,
    io,
    mem::offset_of,
    path::Path,
    process::Command,
};

// Accept only the forms used by the public header. In particular an
// unreviewed packing directive cannot silently change the computed offsets.
struct Header {
    tokens: VecDeque<String>,
    constants: BTreeMap<String, u64>,
}

impl Header {
    fn read() -> Self {
        let mut text = include_str!("../../include/gatekit.h").to_owned();
        while let Some(start) = text.find("/*") {
            let end = text[start..].find("*/").expect("unterminated comment");
            text.replace_range(start..start + end + 2, " ");
        }
        for c in "{}[](),;*=".chars() {
            text = text.replace(c, &format!(" {c} "));
        }
        let mut header = Self {
            tokens: text.split_whitespace().map(String::from).collect(),
            constants: BTreeMap::new(),
        };
        header.expect("#ifndef GATEKIT_H #define GATEKIT_H");
        header.expect("#include <stdint.h> #include <stddef.h>");
        header.expect("#ifdef __cplusplus extern \"C\" { #endif");
        header
    }

    fn next(&mut self) -> String {
        self.tokens
            .pop_front()
            .expect("unexpected end of gatekit.h")
    }

    fn take(&mut self, token: &str) -> bool {
        self.tokens.pop_front_if(|t| t == token).is_some()
    }

    fn expect(&mut self, text: &str) {
        for token in text.split_whitespace() {
            assert_eq!(self.next(), token, "expected {text} in gatekit.h");
        }
    }

    fn enums(&mut self) {
        while self.take("enum") {
            self.expect("{");
            let mut value = 0;
            loop {
                let key = self.next();
                if self.take("=") {
                    let term = self.next();
                    value = if let Some(hex) = term.strip_prefix("0x") {
                        u64::from_str_radix(hex, 16).unwrap()
                    } else if self.take("<<") {
                        self.constants[&term]
                            .checked_shl(self.next().parse().unwrap())
                            .unwrap()
                    } else {
                        assert!(
                            !term.starts_with('0') || term == "0",
                            "octal literal {term}"
                        );
                        term.parse().unwrap()
                    };
                }
                assert!(self.constants.insert(key, value).is_none());
                if self.take("}") {
                    break;
                }
                self.expect(",");
                value += 1;
            }
            self.expect(";");
        }
    }

    fn callback<T: Declaration>(&mut self, name: &str) {
        self.enums();
        self.expect("typedef");
        self.expect(T::BASE);
        T::read(self, name);
        self.expect(";");
    }
}

// Infer each field's type from the compiled SDK. Equal-width changes (e.g.
// size_t vs uint64_t, const vs mutable or a callback parameter) matter too.
trait Declaration {
    const BASE: &'static str;
    fn read(header: &mut Header, name: &str) {
        header.expect(name);
    }
}

macro_rules! types {
    ($($ty:ty => $name:literal),* $(,)?) => {
        $(impl Declaration for $ty {
            const BASE: &'static str = $name;
        })*
    };
}

types! {
    () => "void",
    u32 => "uint32_t",
    i32 => "int32_t",
    u64 => "uint64_t",
    usize => "size_t",
    *mut c_void => "void *",
    *mut u8 => "uint8_t *",
    *const u8 => "const uint8_t *",
    *const Api => "const GateKitApi *",
    *const Event => "const GateKitEvent *",
    *const Operation => "const GateKitOperation *",
    *const Parameter => "const GateKitParameter *",
    *const Observation => "const GateKitObservation *",
    *const DeclarationRecord => "const GateKitBinding *",
    *const FieldRange => "const GateKitFieldRange *",
    *const BindingPhase => "const GateKitBindingPhase *",
    *const FieldRequest => "const GateKitFieldRequest *",
    Instance => "GateKitInstance",
    Option<Callback> => "GateKitCallback",
    Option<Handler> => "GateKitHandler",
    Option<Adapter> => "GateKitAdapter",
    Option<Observer> => "GateKitObserver",
}

impl<const N: usize> Declaration for [u8; N] {
    const BASE: &'static str = "uint8_t";

    fn read(header: &mut Header, name: &str) {
        header.expect(name);
        header.expect("[");
        header.expect(&N.to_string());
        header.expect("]");
    }
}

macro_rules! signature {
    ($first:ident $(, $arg:ident)*) => {
        impl<R: Declaration, $first: Declaration, $($arg: Declaration),*>
            Declaration for unsafe extern "C" fn($first, $($arg),*) -> R
        {
            const BASE: &'static str = R::BASE;

            fn read(header: &mut Header, name: &str) {
                if name == "GateKitPluginInit" {
                    header.expect(name);
                } else {
                    header.expect("( *");
                    header.expect(name);
                    header.expect(")");
                }
                header.expect("(");
                for (i, ty) in [$first::BASE, $($arg::BASE),*].iter().enumerate() {
                    if i != 0 {
                        header.expect(",");
                    }
                    header.expect(ty);
                    // Parameter names are optional in a prototype.
                    header.tokens.pop_front_if(|t| t.starts_with(char::is_alphabetic));
                }
                header.expect(")");
            }
        }
        signature!($($arg),*);
    };
    () => {};
}

signature!(A, B, C, D, E, F, G, H, I);

fn field<R, T: Declaration>(
    header: &mut Header,
    layout: &mut Layout,
    previous: &mut Option<&'static str>,
    name: &str,
    offset: usize,
    _: fn(&R) -> &T,
) {
    if previous.is_some() && header.take(",") {
        assert_eq!(*previous, Some(T::BASE), "{name} in a grouped declaration");
        // In a group each pointer needs its own star.
        if T::BASE.ends_with('*') {
            header.expect("*");
        }
    } else {
        if previous.is_some() {
            header.expect(";");
        }
        header.expect(T::BASE);
    }
    T::read(header, name);
    *previous = Some(T::BASE);
    let (extended, expected) = layout.extend(Layout::new::<T>()).unwrap();
    assert_eq!(offset, expected, "offset of {name}");
    *layout = extended;
}

#[test]
fn declarations_match_the_sdk() {
    let mut header = Header::read();
    records(&mut header);
    header.expect(<Init as Declaration>::BASE);
    Init::read(&mut header, "GateKitPluginInit");
    header.expect("; #ifdef __cplusplus } #endif #endif");
    assert!(header.tokens.is_empty());
    let mut check = |name: &str, expected: u64| {
        assert_eq!(header.constants.remove(name), Some(expected), "{name}");
    };
    macro_rules! constants {
        ($($name:ident),* $(,)?) => {
            $(check(concat!("GK_", stringify!($name)), $name as u64);)*
        };
    }
    constants!(
        ABI,
        PACKAGE_ROOT,
        PROFILE_ROOT,
        RESOURCE,
        CAMPAIGN,
        STORAGE_READ,
        STORAGE_WRITE,
        RESOLVED_RESOURCES,
        RESOURCE_ACK,
        RESOURCE_PREPARE,
        RESOURCE_COMMIT,
        RESOURCE_ABORT,
        READY,
        WORLD_ENTER,
        WORLD_LEAVE,
        BEFORE_SAVE,
        AFTER_SAVE,
        SHUTDOWN,
        KEY_DOWN,
        CATALOG_CHANGED,
        RESOLVED,
        RESEARCH,
        RESOURCES_CHANGED,
        CAN_SAVE,
        CAN_INPUT,
        CAN_WORLD,
        CAN_LOCALIZE,
        CAN_RESEARCH,
        LOCALE,
        MESSAGE,
        HANDLE,
        GAME_TEXT,
        TEXT,
        INTEGER,
        NUMBER,
        BOOLEAN,
        MAX_PARAMETERS,
        PROVIDE,
        RESPOND,
        SUBMIT,
        RESULTS,
        TRANSFORM,
        REVISION,
        ATTACH,
        VERIFY,
        DETACH,
        VERIFY_GONE,
        OK,
        REJECTED,
        UNCERTAIN,
        FIELD_ENTER,
        FIELD_LEAVE,
        FIELD_STORAGE,
        FIELD_CLAIM,
        FIELD_CURRENT,
        FIELD_RELEASE,
        FIELD_LIMIT,
    );
    check("GK_BINDING_LIMIT", bindings::LIMIT as u64);
    for (role, shift) in [("SPEAKER", SPEAKER_SHIFT), ("LISTENER", LISTENER_SHIFT)] {
        for (name, gender) in [("FEMALE", Gender::Female), ("NEUTRAL", Gender::Neutral)] {
            check(&format!("GK_{role}_{name}"), (gender as u64) << shift);
        }
    }
    assert!(
        header.constants.is_empty(),
        "unverified constants: {:?}",
        header.constants
    );
}

#[derive(Debug, PartialEq)]
struct Record<'a> {
    size: usize,
    fields: Vec<(usize, &'a str)>,
}

fn records(header: &mut Header) -> Vec<Record<'static>> {
    let mut records = Vec::new();
    macro_rules! layout {
        ($rust:ident, $c:ident, $($field:ident),+ $(,)?) => {{
            // A field added inside tail padding can leave the total size unchanged.
            let _: fn(&$rust) = |$rust { $($field: _),+ }| {};
            header.enums();
            header.expect("typedef struct {");
            let mut layout = Layout::new::<()>();
            let mut previous = None;
            $(field(header, &mut layout, &mut previous, stringify!($field),
                offset_of!($rust, $field), |record: &$rust| &record.$field);)+
            header.expect("; }");
            header.expect(stringify!($c));
            header.expect(";");
            assert_eq!(layout.pad_to_align(), Layout::new::<$rust>(), stringify!($c));
            records.push(Record {
                size: size_of::<$rust>(),
                fields: vec![$((offset_of!($rust, $field), stringify!($field))),+],
            });
        }};
    }
    layout!(
        Parameter,
        GateKitParameter,
        size,
        kind,
        name,
        name_len,
        text,
        text_len,
        bits
    );
    layout!(Event, GateKitEvent, size, kind, generation, value);
    header.callback::<Callback>("GateKitCallback");
    layout!(
        Operation,
        GateKitOperation,
        size,
        generation,
        request_stride,
        response_stride,
        name,
        name_len,
        phase,
        phase_len,
        reserved
    );
    header.callback::<Handler>("GateKitHandler");
    layout!(
        Instance,
        GateKitInstance,
        world,
        entity,
        model,
        skeleton,
        generation
    );
    layout!(
        Observation,
        GateKitObservation,
        size,
        phase,
        key,
        revision,
        epoch,
        instance
    );
    header.callback::<Adapter>("GateKitAdapter");
    header.callback::<Observer>("GateKitObserver");
    layout!(
        DeclarationRecord,
        GateKitBinding,
        size,
        exclusive,
        key,
        image,
        module,
        storage,
        instance,
        offset,
        length,
        alias,
        alias_len,
        representation,
        representation_len,
        adapter,
        observer
    );
    layout!(FieldRange, GateKitFieldRange, offset, length);
    layout!(BindingPhase, GateKitBindingPhase, key, phase);
    layout!(
        FieldRequest,
        GateKitFieldRequest,
        size,
        phase,
        key,
        revision,
        epoch,
        instance,
        subkey,
        family,
        family_len,
        representation,
        representation_len,
        ranges,
        range_count,
        phases,
        phase_count
    );
    layout!(
        Api,
        GateKitApi,
        size,
        abi,
        build,
        reserved,
        capabilities,
        context,
        log,
        read,
        write,
        subscribe,
        localize,
        exchange,
        replace_bindings,
        notify,
        fields
    );
    records
}

#[test]
#[ignore = "run from an x64 MSVC developer prompt or set GATEKIT_CL and INCLUDE"]
fn msvc_lays_out_the_shipped_header_like_rust() -> io::Result<()> {
    let header = Path::new(env!("CARGO_MANIFEST_DIR")).join("../include/gatekit.h");
    let check = |args: &[&str]| -> io::Result<String> {
        let output = Command::new(env::var_os("GATEKIT_CL").unwrap_or_else(|| "cl.exe".into()))
            .args(["/nologo", "/Zs", "/W4", "/WX"])
            .args(args)
            .arg(&header)
            .output()?;
        assert!(output.status.success(), "{output:?}");
        Ok(String::from_utf8_lossy(&output.stdout).into_owned())
    };
    check(&["/TC", "/std:c17"])?;
    // MSVC reports record layouts only through the C++ front end. Exclude
    // built-in types from the standard headers by matching complete records.
    let output = check(&["/TP", "/std:c++20", "/d1reportAllClassLayout"])?;
    let layouts = output
        .split("\nclass ")
        .filter_map(|record| {
            let (heading, body) = record.split_once('\n')?;
            let size = heading
                .split_once("size(")?
                .1
                .split_once(')')?
                .0
                .parse()
                .ok()?;
            let fields = body
                .lines()
                .filter_map(|line| {
                    let (offset, member) = line.split_once('|')?;
                    Some((
                        offset.trim().parse().ok()?,
                        member.split_whitespace().last()?,
                    ))
                })
                .collect();
            Some(Record { size, fields })
        })
        .collect::<Vec<_>>();
    for record in records(&mut Header::read()) {
        assert!(
            layouts.contains(&record),
            "MSVC layout missing: {record:?}\n{output}"
        );
    }
    Ok(())
}
