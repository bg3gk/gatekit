//! Preserve the operating system's PAK search and append selected native
//! projections to that same search. All handles returned to BG3 are real
//! Win32 search handles. No search state lives past FindClose.
use super::{Archive, normalized};
use crate::{
    Plan, drive_path, fail, hold_route,
    media::{NativeView, identity},
    pin,
};
use std::{
    collections::BTreeSet,
    fs::File,
    io,
    os::windows::ffi::OsStrExt,
    path::Path,
    sync::{
        OnceLock,
        atomic::{AtomicUsize, Ordering},
    },
};
use windows_sys::Win32::{
    Foundation::{
        ERROR_FILE_NOT_FOUND, ERROR_NO_MORE_FILES, ERROR_TOO_MANY_OPEN_FILES, GetLastError, HANDLE,
        INVALID_HANDLE_VALUE, SetLastError,
    },
    Storage::FileSystem::{
        FindClose, FindExInfoBasic, FindExInfoStandard, FindExSearchNameMatch, FindFirstFileExW,
        FindFirstFileW, FindNextFileW, WIN32_FIND_DATAW,
    },
};

pub(super) static NATIVE: OnceLock<Native> = OnceLock::new();

#[derive(Default)]
struct Cursor {
    handle: AtomicUsize,
    index: AtomicUsize,
}

pub(super) struct Native {
    _pins: Vec<File>,
    pattern: Vec<u16>,
    first: Vec<u16>,
    rows: Vec<WIN32_FIND_DATAW>,
    // Bound simultaneous searches without allocating or waiting in callbacks.
    cursors: [Cursor; 128],
}

fn wide(path: &Path) -> Vec<u16> {
    path.as_os_str().encode_wide().chain([0]).collect()
}

fn row(source: &[u16], alias: &str) -> io::Result<WIN32_FIND_DATAW> {
    let mut data = WIN32_FIND_DATAW::default();
    // The verified source is a terminated absolute file name, free of wildcards.
    let search = unsafe { FindFirstFileW(source.as_ptr(), &mut data) };
    if search == INVALID_HANDLE_VALUE {
        return Err(io::Error::last_os_error());
    }
    if unsafe { FindClose(search) } == 0 {
        return Err(io::Error::last_os_error());
    }
    data.cAlternateFileName.fill(0);
    data.cFileName.fill(0);
    for (c, unit) in data.cFileName.iter_mut().zip(alias.encode_utf16()) {
        *c = unit;
    }
    Ok(data)
}

impl Native {
    pub(super) fn prepare(plan: &Plan, paths: &mut Vec<Archive>) -> io::Result<bool> {
        let Some(view) = &plan.startup.resources.native else {
            return Ok(false);
        };
        #[cfg(feature = "packages")]
        {
            let base = plan
                .mods
                .parent()
                .and_then(Path::parent)
                .filter(|base| {
                    plan.container_sid.is_some()
                        && plan.mods == base.join("Code/GateKitMods")
                        && crate::player_name(base).is_some()
                })
                .ok_or_else(|| fail("Missing isolated archive route"))?;
            let expected = crate::saves::local_data(&base.join("Home"))?
                .join(crate::saves::PLAYER)
                .join("Mods");
            if view.mods != expected {
                return Err(fail("Unexpected player Mods directory"));
            }
        }
        if !cfg!(feature = "packages") {
            return Err(fail("Media-only launch cannot project packages"));
        }
        let native = Self::from_view(view, &plan.selected, paths)?;
        NATIVE
            .set(native)
            .map_err(|_| fail("Duplicate native archive index"))?;
        Ok(view.archives.iter().any(|a| a.bink))
    }

    fn from_view(
        view: &NativeView,
        selected: &[(String, String)],
        paths: &mut Vec<Archive>,
    ) -> io::Result<Self> {
        let mut pins = hold_route(&view.mods)?;
        let mods = drive_path(&view.mods)?;
        let mut rows = Vec::new();
        let mut owners = BTreeSet::new();
        let mut aliases = BTreeSet::new();
        let mut sources = BTreeSet::new();
        let mut first = None;
        for item in &view.archives {
            item.validate_names()?;
            let name = mods.join(&item.alias);
            if !selected.iter().any(|(id, _)| id == &item.owner)
                || !owners.insert(&item.owner)
                || !sources.insert((item.volume, item.file))
                || !aliases.insert(item.alias.to_ascii_lowercase())
                || item.source.parent() != Some(view.mods.as_path())
                || item
                    .source
                    .file_name()
                    .is_none_or(|s| item.source != view.mods.join(s))
                || view.mods.join(&item.alias).try_exists()?
            {
                return Err(fail("Unselected or conflicting native PAK projection"));
            }
            let file = pin(&item.source, false)?;
            if identity(&file, &item.source, item.bink)? != (item.volume, item.file, item.length) {
                return Err(fail("Native package changed after verification"));
            }
            pins.push(file);
            let source = wide(&item.source);
            rows.push(row(&source, &item.alias)?);
            first.get_or_insert_with(|| source.clone());
            paths.push(Archive {
                projected: true,
                name: name.as_os_str().encode_wide().map(normalized).collect(),
                source,
            });
        }
        let first = first.ok_or_else(|| fail("Empty native archive plan"))?;
        let pattern = mods
            .join("*.pak")
            .as_os_str()
            .encode_wide()
            .map(normalized)
            .collect();
        Ok(Self {
            _pins: pins,
            first,
            pattern,
            rows,
            cursors: std::array::from_fn(|_| Cursor::default()),
        })
    }

    unsafe fn matches(&self, path: *const u16) -> bool {
        if path.is_null() {
            return false;
        }
        // Win32 supplies a terminated string. Stop at the longest possible
        // exact match, including an optional verbatim drive prefix.
        for n in 0..=self.pattern.len() + 4 {
            if unsafe { *path.add(n) } == 0 {
                let units = unsafe { std::slice::from_raw_parts(path, n) };
                let units = units.strip_prefix(&[92, 92, 63, 92]).unwrap_or(units);
                return self
                    .pattern
                    .iter()
                    .copied()
                    .eq(units.iter().copied().map(normalized));
            }
        }
        false
    }

    fn cursor(&self, h: HANDLE) -> Option<&Cursor> {
        if h.is_null() || h == INVALID_HANDLE_VALUE {
            return None;
        }
        self.cursors
            .iter()
            .find(|s| s.handle.load(Ordering::Acquire) == h as usize)
    }

    unsafe fn begin(
        &self,
        path: *const u16,
        out: *mut WIN32_FIND_DATAW,
        mut search: impl FnMut(*const u16) -> HANDLE,
    ) -> HANDLE {
        if out.is_null() || !unsafe { self.matches(path) } {
            return search(path);
        }
        let mut h = search(path);
        let mut index = 0;
        if h == INVALID_HANDLE_VALUE {
            if unsafe { GetLastError() } != ERROR_FILE_NOT_FOUND {
                return h;
            }
            h = search(self.first.as_ptr());
            if h == INVALID_HANDLE_VALUE {
                return h;
            }
            unsafe { out.write(self.rows[0]) };
            index = 1;
        }
        // A newly returned OS handle is private to this call until we return.
        for slot in &self.cursors {
            if slot
                .handle
                .compare_exchange(0, h as usize, Ordering::AcqRel, Ordering::Relaxed)
                .is_ok()
            {
                slot.index.store(index, Ordering::Release);
                return h;
            }
        }
        unsafe {
            FindClose(h);
            SetLastError(ERROR_TOO_MANY_OPEN_FILES)
        };
        INVALID_HANDLE_VALUE
    }

    unsafe fn advance(&self, h: HANDLE, out: *mut WIN32_FIND_DATAW) -> i32 {
        let Some(slot) = self.cursor(h) else {
            return unsafe { FindNextFileW(h, out) };
        };
        let index = slot.index.load(Ordering::Acquire);
        if index == 0 {
            let ok = unsafe { FindNextFileW(h, out) };
            if ok != 0 || unsafe { GetLastError() } != ERROR_NO_MORE_FILES {
                return ok;
            }
        }
        if let Some(data) = self.rows.get(index)
            && !out.is_null()
        {
            unsafe { out.write(*data) };
            slot.index.store(index + 1, Ordering::Release);
            return 1;
        }
        unsafe { SetLastError(ERROR_NO_MORE_FILES) };
        0
    }

    unsafe fn close(&self, h: HANDLE) -> i32 {
        // Remove the cursor before Windows can reuse the numeric handle.
        if let Some(slot) = self.cursor(h) {
            slot.handle.store(0, Ordering::Release);
        }
        unsafe { FindClose(h) }
    }
}

unsafe extern "system" fn first(path: *const u16, out: *mut WIN32_FIND_DATAW) -> HANDLE {
    let search = |path| unsafe { FindFirstFileW(path, out) };
    match NATIVE.get() {
        Some(n) => unsafe { n.begin(path, out, search) },
        None => search(path),
    }
}
unsafe extern "system" fn first_ex(
    path: *const u16,
    level: i32,
    out: *mut core::ffi::c_void,
    op: i32,
    filter: *const core::ffi::c_void,
    flags: u32,
) -> HANDLE {
    let search = |path| unsafe { FindFirstFileExW(path, level, out, op, filter, flags) };
    if (level == FindExInfoStandard || level == FindExInfoBasic)
        && op == FindExSearchNameMatch
        && filter.is_null()
        && let Some(n) = NATIVE.get()
    {
        return unsafe { n.begin(path, out.cast(), search) };
    }
    search(path)
}
unsafe extern "system" fn next(h: HANDLE, out: *mut WIN32_FIND_DATAW) -> i32 {
    match NATIVE.get() {
        Some(n) => unsafe { n.advance(h, out) },
        None => unsafe { FindNextFileW(h, out) },
    }
}
unsafe extern "system" fn done(h: HANDLE) -> i32 {
    match NATIVE.get() {
        Some(n) => unsafe { n.close(h) },
        None => unsafe { FindClose(h) },
    }
}

pub(super) fn routes() -> [(&'static str, usize, usize); 4] {
    [
        (
            "FindFirstFileW",
            FindFirstFileW as *const () as usize,
            first as *const () as usize,
        ),
        (
            "FindFirstFileExW",
            FindFirstFileExW as *const () as usize,
            first_ex as *const () as usize,
        ),
        (
            "FindNextFileW",
            FindNextFileW as *const () as usize,
            next as *const () as usize,
        ),
        (
            "FindClose",
            FindClose as *const () as usize,
            done as *const () as usize,
        ),
    ]
}

#[cfg(all(test, feature = "packages"))]
mod tests;
