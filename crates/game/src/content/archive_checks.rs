use super::*;

#[test]
fn secondary_directory_requires_a_verified_stock_fingerprint() -> io::Result<()> {
    use sha2::{Digest, Sha256};
    super::tests::fixture(|dir, _, _| {
        let path = dir.join("stock.pak");
        let mut bytes = super::tests::pack(&[("mesh", b"test")]);
        let start = u64::from_le_bytes(archive::bytes(&bytes, 8)?) as usize;
        bytes[20] = 0x12;
        bytes.extend_from_slice(&1u32.to_le_bytes());
        bytes.push(123);
        let size = (bytes.len() - start) as u32;
        bytes[16..20].copy_from_slice(&size.to_le_bytes());
        let hash = Sha256::new()
            .chain_update(&bytes[..40])
            .chain_update(&bytes[start..])
            .finalize();
        let expected = format!("{hash:x}");
        std::fs::write(&path, &bytes)?;
        assert!(Archive::open(&path).is_err());
        assert_eq!(
            Archive::verified_stock_index(&path, &expected)?.read("mesh")?,
            b"test"
        );
        *bytes.last_mut().unwrap() ^= 1;
        std::fs::write(&path, &bytes)?;
        assert!(Archive::verified_stock_index(&path, &expected).is_err());
        Ok(())
    })
}
