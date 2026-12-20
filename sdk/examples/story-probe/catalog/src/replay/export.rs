//! Select an exact launch in the private plugin journal.
use super::*;
use std::path::Path;
mod journal;

pub(crate) fn read(dir: &Path, keys: &[String]) -> io::Result<String> {
    let [image, session, profile, pin, pid, born] = keys else {
        return Err(io::Error::other(
            "Expected image, session, profile, package pin, PID and process creation time",
        ));
    };
    let pid = pid.parse::<u32>().map_err(io::Error::other)?;
    let born = born.parse::<u64>().map_err(io::Error::other)?;
    require(
        matches!(image.as_str(), "bg3.exe" | "bg3_dx11.exe")
            && pid != 0
            && born != 0
            && !profile.is_empty()
            && pin.len() == 64
            && session.len() == 32
            && pin
                .bytes()
                .chain(session.bytes())
                .all(|b| b.is_ascii_hexdigit()),
        "Invalid export identity",
    )?;
    let want = json!({"session":session,"profile":profile,"package":pin,"pid":pid,"born":born,"image":image,
        "build":serde_json::from_str::<Value>(FIXTURE)?["build"],"sha256":stock(image)?,"osiris":stock("Osiris.dll")?});
    journal::read(dir, &want)
}
