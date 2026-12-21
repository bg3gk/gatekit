//! Two resolved stock records in, one Create operation out.
#![no_std]

const SCHEMA: &str = "example/supplies/stock";
static mut BUFFER: [u8; 65536] = [0; 65536];

#[panic_handler]
fn panic(_: &core::panic::PanicInfo<'_>) -> ! {
    core::arch::wasm32::unreachable()
}

#[unsafe(no_mangle)]
pub extern "C" fn gatekit_buffer() -> u32 {
    (&raw mut BUFFER).cast::<u8>() as u32
}

#[unsafe(export_name = "gatekit:prepare@1")]
pub extern "C" fn prepare(len: u32) -> u32 {
    let scratch = &raw mut BUFFER;
    // SAFETY: Prepare owns this instance for the duration of the callback.
    let buffer = unsafe { &mut *scratch };
    let mut input = &buffer[..len as usize];
    expect(&mut input, &[0x82]); // Array of two declared reads.
    let north = stock(&mut input, "north");
    let south = stock(&mut input, "south");
    assert!(input.is_empty());
    let total = north.checked_add(south).expect("stock count overflow");

    // Definite CBOR maps use shortest keys first, then byte order.
    let mut out = Output { buffer, used: 0 };
    out.put(&[0x81, 0xa6]); // One operation with six keys.
    out.text("path");
    out.put(&[0x80]);
    out.text("action");
    out.put(&[0xa2]);
    out.text("value");
    out.put(&[0xa1]);
    out.text("count");
    out.number(total);
    out.text("action");
    out.text("create");
    out.text("native");
    out.put(&[0xf6]); // null
    out.text("record");
    out.put(&[0xa2]);
    out.text("id");
    out.text("total");
    out.text("schema");
    out.text(SCHEMA);
    out.text("ordinal");
    out.number(0);
    out.text("original");
    out.put(&[0xf6]);
    out.used as u32
}

// Only the fixed schema above is accepted. Invalid input traps the guest.
fn expect(input: &mut &[u8], prefix: &[u8]) {
    *input = input.strip_prefix(prefix).expect("unexpected stock input");
}

fn stock(input: &mut &[u8], id: &str) -> u16 {
    expect(input, &[0x82, 0xa2]); // [key, value], key has two fields.
    for text in ["id", id, "schema", SCHEMA] {
        expect(input, &[0x60 + text.len() as u8]);
        expect(input, text.as_bytes());
    }
    expect(input, b"\xa1\x65count");
    match *input {
        [n @ 0..=23, rest @ ..] => {
            *input = rest;
            u16::from(*n)
        }
        [24, n, rest @ ..] => {
            *input = rest;
            u16::from(*n)
        }
        [25, hi, lo, rest @ ..] => {
            *input = rest;
            u16::from_be_bytes([*hi, *lo])
        }
        _ => panic!("expected a stock count"),
    }
}

struct Output<'a> {
    buffer: &'a mut [u8],
    used: usize,
}

impl Output<'_> {
    fn put(&mut self, data: &[u8]) {
        let end = self.used + data.len();
        self.buffer[self.used..end].copy_from_slice(data);
        self.used = end;
    }

    fn text(&mut self, text: &str) {
        assert!(text.len() < 24);
        self.put(&[0x60 + text.len() as u8]);
        self.put(text.as_bytes());
    }

    fn number(&mut self, n: u16) {
        match n {
            0..=23 => self.put(&[n as u8]),
            24..=255 => self.put(&[24, n as u8]),
            _ => {
                self.put(&[25]);
                self.put(&n.to_be_bytes());
            }
        }
    }
}
