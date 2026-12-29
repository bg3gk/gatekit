//! Fixed records for package operations. The transport is little-endian
//! with no implicit padding. Rust layout and pointers never cross the wire.
#[cfg(not(target_arch = "wasm32"))]
mod generate;
#[cfg(test)]
mod tests;
#[cfg(any(test, target_arch = "wasm32"))]
#[doc(hidden)]
pub mod wasm;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Service {
    pub operation: &'static str,
    pub generation: u32,
    pub side: &'static str,
    pub phase: &'static str,
    pub description: &'static str,
    pub request: Layout,
    pub response: Layout,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Layout {
    pub name: &'static str,
    pub size: usize,
    pub fields: &'static [Field],
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Field {
    pub name: &'static str,
    pub scalar: &'static str,
    /// A single-element array has the same stride as its scalar.
    pub array: bool,
    pub count: usize,
    pub size: usize,
}

pub trait Record: Sized {
    const LAYOUT: Layout;
    fn decode(bytes: &[u8]) -> Option<Self>;
    fn encode(&self, bytes: &mut [u8]) -> Option<()>;
}

mod sealed {
    pub trait Scalar {}
    pub trait Wire {}
}

#[doc(hidden)]
pub trait Wire: sealed::Wire + Copy {
    const SIZE: usize;
    const SCALAR: &'static str;
    const ARRAY: bool = false;
    const COUNT: usize;
    fn read(bytes: &[u8]) -> Option<Self>;
    fn write(self, bytes: &mut [u8]);
    fn valid(self) -> bool;
}

macro_rules! scalar {
    ($ty:ty, $check:expr) => {
        impl sealed::Scalar for $ty {}
        impl sealed::Wire for $ty {}
        impl Wire for $ty {
            const SIZE: usize = size_of::<Self>();
            const SCALAR: &'static str = stringify!($ty);
            const COUNT: usize = 1;
            fn read(bytes: &[u8]) -> Option<Self> {
                let value = Self::from_le_bytes(bytes.try_into().ok()?);
                value.valid().then_some(value)
            }
            fn write(self, bytes: &mut [u8]) {
                bytes.copy_from_slice(&self.to_le_bytes());
            }
            fn valid(self) -> bool {
                ($check)(self)
            }
        }
    };
}

scalar!(u8, |_| true);
scalar!(i16, |_| true);
scalar!(u32, |_| true);
scalar!(i32, |_| true);
scalar!(u64, |_| true);
scalar!(i64, |_| true);
scalar!(f32, f32::is_finite);

impl<T: sealed::Scalar, const N: usize> sealed::Wire for [T; N] {}
impl<T: Wire + sealed::Scalar + Default, const N: usize> Wire for [T; N] {
    const SIZE: usize = T::SIZE * N;
    const SCALAR: &'static str = T::SCALAR;
    const ARRAY: bool = true;
    const COUNT: usize = N;
    fn read(bytes: &[u8]) -> Option<Self> {
        if bytes.len() != Self::SIZE {
            return None;
        }
        let mut values = [T::default(); N];
        for (value, chunk) in values.iter_mut().zip(bytes.chunks_exact(T::SIZE)) {
            *value = T::read(chunk)?;
        }
        Some(values)
    }
    fn write(self, bytes: &mut [u8]) {
        for (value, chunk) in self.into_iter().zip(bytes.chunks_exact_mut(T::SIZE)) {
            value.write(chunk);
        }
    }
    fn valid(self) -> bool {
        self.into_iter().all(Wire::valid)
    }
}

#[doc(hidden)]
#[macro_export]
macro_rules! __gatekit_record {
    ($(#[$doc:meta])* $name:ident { $($(#[$attr:meta])* $field:ident: $ty:ty),+ $(,)? }) => {
        $(#[$doc])*
        #[derive(Clone, Copy, Debug, PartialEq)]
        pub struct $name { $($(#[$attr])* pub $field: $ty),+ }

        impl $name {
            /// Exact encoded length in bytes.
            pub const SIZE: usize = 0 $(+ <$ty as $crate::services::Wire>::SIZE)+;

            /// Decode one fixed record. The input must have exactly [Self::SIZE] bytes.
            pub fn decode(bytes: &[u8]) -> Option<Self> {
                <Self as $crate::services::Record>::decode(bytes)
            }
            /// Encode one record into a buffer of exactly [Self::SIZE] bytes.
            pub fn encode(&self, bytes: &mut [u8]) -> Option<()> {
                <Self as $crate::services::Record>::encode(self, bytes)
            }
        }
        const _: () = {
            $(assert!(<$ty as $crate::services::Wire>::SIZE > 0);)+
            assert!($name::SIZE <= 65536);
        };
        impl $crate::services::Record for $name {
            const LAYOUT: $crate::services::Layout = $crate::services::Layout {
                name: stringify!($name), size: Self::SIZE,
                fields: &[$($crate::services::Field {
                    name: stringify!($field),
                    scalar: <$ty as $crate::services::Wire>::SCALAR,
                    array: <$ty as $crate::services::Wire>::ARRAY,
                    count: <$ty as $crate::services::Wire>::COUNT,
                    size: <$ty as $crate::services::Wire>::SIZE,
                }),+],
            };
            fn decode(mut bytes: &[u8]) -> Option<Self> {
                use $crate::services::Wire;
                if bytes.len() != Self::SIZE { return None; }
                Some(Self {
                    $($field: <$ty as Wire>::read(bytes.split_off(..<$ty as Wire>::SIZE)?)?),+
                })
            }
            fn encode(&self, mut bytes: &mut [u8]) -> Option<()> {
                use $crate::services::Wire;
                if bytes.len() != Self::SIZE $(|| !self.$field.valid())+ { return None; }
                $(self.$field.write(bytes.split_off_mut(..<$ty as Wire>::SIZE)?);)+
                Some(())
            }
        }
    }
}

/// Define the typed request, response, generation and semantics together.
/// Only explicit imports and exports contribute to a package's metadata.
#[macro_export]
macro_rules! service {
    ($vis:vis mod $module:ident {
        operation: $op:literal, generation: $generation:literal,
        side: $side:literal, phase: $phase:literal, description: $description:literal,
        request $input:ident $input_fields:tt, response $output:ident $output_fields:tt $(,)?
    }) => {
        $vis mod $module {
            pub const OPERATION: &str = $op;
            pub const GENERATION: u32 = $generation;
            pub const PHASE: &str = $phase;
            const _: () = assert!(GENERATION != 0 && !PHASE.is_empty());
            $crate::__gatekit_record!($input $input_fields);
            $crate::__gatekit_record!($output $output_fields);
            #[doc(hidden)]
            pub type __Input = $input;
            #[doc(hidden)]
            pub type __Output = $output;
            pub const SERVICE: $crate::services::Service = $crate::services::Service {
                operation: OPERATION, generation: GENERATION, side: $side,
                phase: PHASE, description: $description,
                request: <$input as $crate::services::Record>::LAYOUT,
                response: <$output as $crate::services::Record>::LAYOUT,
            };
            #[doc(hidden)]
            pub const KEY: &str = concat!($op, "\t", stringify!($generation));
        }
        // export_name requires a literal. Reuse the declaration's tokens
        // when generating the entry for a Rust-to-Wasm package.
        #[doc(hidden)]
        #[macro_export]
        macro_rules! $module {
            (transform) => { concat!("gatekit_transform:", $op, "@", stringify!($generation)) };
            () => { concat!("gatekit:", $op, "@", stringify!($generation)) };
        }
    }
}

#[doc(hidden)]
pub const fn row<const N: usize>(parts: [&str; 3]) -> [u8; N] {
    let mut bytes = [0; N];
    let mut n = 0;
    let mut part = 0;
    while part < parts.len() {
        let raw = parts[part].as_bytes();
        let mut index = 0;
        while index < raw.len() {
            bytes[n] = raw[index];
            n += 1;
            index += 1;
        }
        part += 1;
    }
    bytes
}

#[doc(hidden)]
#[macro_export]
macro_rules! __gatekit_reference {
    ($module:path, $kind:literal, $feature:literal, $direction:ident) => {{
        use $module as service;
        const PREFIX: &str = concat!("GK1\t", $kind, "\t");
        const SUFFIX: &str = concat!("\t", $feature, "\t", module_path!(), ":", line!(), "\n");
        const LENGTH: usize = PREFIX.len() + service::KEY.len() + SUFFIX.len();
        // Preserve only referenced service descriptions through release
        // linking. The section contains byte arrays without relocations.
        #[unsafe(link_section = ".gkops")]
        static RECORD: [u8; LENGTH] = $crate::services::row([PREFIX, service::KEY, SUFFIX]);
        $crate::exchange::$direction::__reference(service::SERVICE, &RECORD)
    }};
}

#[macro_export]
macro_rules! import_service {
    ($module:path, $feature:literal) => {
        $crate::__gatekit_reference!($module, "required", $feature, Imported)
    };
    (optional $module:path, $feature:literal) => {
        $crate::__gatekit_reference!($module, "optional", $feature, Imported)
    };
}

#[macro_export]
macro_rules! export_service {
    ($module:path) => {
        $crate::__gatekit_reference!($module, "export", "", Exported)
    };
}

/// Supply the panic entry once in a no_std Wasm guest. The Host handles the
/// resulting trap at the same boundary as other faults in a callback.
#[macro_export]
macro_rules! wasm_guest {
    () => {
        #[panic_handler]
        fn panic(_: &core::panic::PanicInfo<'_>) -> ! {
            core::arch::wasm32::unreachable()
        }
    };
}

/// One guest callback for a fixed-size operation, without imports or WASI.
/// Use `wasm_handler!(optional lamp, "Brightness", adjust)` to keep other
/// callbacks available when there is no unique provider for this operation.
#[macro_export]
macro_rules! wasm_handler {
    ($module:path, $handler:path) => {
        $crate::wasm_handler!(@export $module, $handler, "");
    };
    (optional $module:path, $feature:literal, $handler:path) => {
        $crate::wasm_handler!(@export $module, $handler, concat!("?", $feature));
    };
    (@export $module:path, $handler:path, $suffix:expr) => {
        const _: () = {
            use $module as service;
            #[unsafe(export_name = concat!(service!(), $suffix))]
            pub extern "C" fn dispatch(length: i32) -> i32 {
                $crate::services::wasm::dispatch::<service::__Input, service::__Output>(
                    length, $handler,
                )
            }
        };
    };
}
