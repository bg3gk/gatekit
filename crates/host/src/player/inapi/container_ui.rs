//! Steam 27290467. The selected VM can precede the window or survive behind
//! a dialogue. Confirm the actual selection and the grid under the UI lock.
use super::{
    Error, LIVE, Source, Target, client, dialogue, observe, sample_local, unchanged, world,
};
use std::{
    ffi::CStr,
    marker::PhantomData,
    mem::{offset_of, transmute},
};
use windows_sys::Win32::System::Threading::{CRITICAL_SECTION, GetCurrentThreadId};

type Result<T> = std::result::Result<T, Error>;
type Child = unsafe extern "C" fn(usize, u32) -> usize;

fn require(condition: bool) -> Result<()> {
    condition.then_some(()).ok_or(Error::Unavailable)
}

pub(in crate::player) fn copy<const N: usize>(at: usize, offset: usize) -> Result<[u8; N]> {
    let src = at.checked_add(offset).ok_or(Error::Unavailable)?;
    let mut bytes = [0; N];
    require(at >= 65536 && src.checked_add(N).is_some() && world::local(src, &mut bytes))?;
    Ok(bytes)
}

fn present(value: usize) -> Result<usize> {
    require(value != 0)?;
    Ok(value)
}

/// All addresses obtained from this view expire on return to the game.
/// This view must stay on the thread owning the current predicate callback.
pub(in crate::player) struct Ui {
    base: usize,
    vk: bool,
    generation: u64,
    root: usize,
    thread: PhantomData<*mut ()>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::player) struct Owner {
    pub id: u16,
    pub game: usize,
    pub local: usize,
    pub ui: usize,
    pub selected: usize,
}

impl Ui {
    /// # Safety
    /// Only immediately after the original UI predicate update, before
    /// returning from that callback. Do not retain this view or any node.
    pub(in crate::player) unsafe fn from_pred(pred: usize) -> Result<Self> {
        let (generation, proof) = LIVE.get().ok_or(Error::Unavailable)?.client_view()?;
        require(proof.party == super::VULKAN || proof.party == super::DX11)?;
        unsafe {
            Self::locked(
                pred,
                proof.base as usize,
                proof.party == super::VULKAN,
                generation,
            )
        }
    }

    /// # Safety
    /// The same predicate phase as from_pred, with the authenticated image
    /// from the installed binding. Zero generation permits presentation only.
    pub(super) unsafe fn locked(
        pred: usize,
        base: usize,
        vk: bool,
        generation: u64,
    ) -> Result<Self> {
        let mut ui = Self {
            base,
            vk,
            generation,
            root: 0,
            thread: PhantomData,
        };
        let resources = ui.word(ui.peer(0x62d20b0, 0x6048958), 0)?;
        let owner = ui.word(resources, 0x130)?;
        require(pred != 0 && ui.word(owner, 0x160)? == pred)?;
        let lock = owner.checked_add(0x258).ok_or(Error::Unavailable)?;
        let recursion =
            i32::from_le_bytes(copy(lock, offset_of!(CRITICAL_SECTION, RecursionCount))?);
        require(
            recursion > 0
                && ui.word(lock, offset_of!(CRITICAL_SECTION, OwningThread))?
                    == unsafe { GetCurrentThreadId() } as usize,
        )?;
        let screen = present(ui.word(owner, 0x120)?)?;
        ui.root = unsafe { ui.find(screen, c"ContentRoot")? };
        Ok(ui)
    }

    pub(in crate::player) fn base(&self) -> usize {
        self.base
    }
    pub(in crate::player) fn root(&self) -> usize {
        self.root
    }
    pub(in crate::player) fn peer(&self, v: u32, d: u32) -> usize {
        self.base + if self.vk { v } else { d } as usize
    }
    pub(in crate::player) fn word(&self, x: usize, offset: usize) -> Result<usize> {
        Ok(usize::from_le_bytes(copy(x, offset)?))
    }
    pub(in crate::player) fn byte(&self, x: usize, offset: usize) -> Result<u8> {
        Ok(copy::<1>(x, offset)?[0])
    }
    pub(in crate::player) fn flag(&self, x: usize, offset: usize) -> Result<bool> {
        match self.byte(x, offset)? {
            0 => Ok(false),
            1 => Ok(true),
            _ => Err(Error::Unavailable),
        }
    }

    fn method(&self, node: usize, offset: usize) -> Result<usize> {
        self.checked_method(self.word(self.word(node, 0)?, offset)?)
    }
    fn checked_method(&self, entry: usize) -> Result<usize> {
        let rva = entry.checked_sub(self.base).ok_or(Error::Unavailable)?;
        let size = if self.vk { 86_376_983 } else { 86_282_903 };
        require((4096..4096 + size).contains(&rva))?;
        Ok(entry)
    }

    /// # Safety
    /// The node must be the live namescope or an element of this traversal.
    pub(in crate::player) unsafe fn find(&self, node: usize, key: &CStr) -> Result<usize> {
        let find: unsafe extern "C" fn(usize, *const i8) -> usize =
            unsafe { transmute(self.peer(0x45c6750, 0x45ac330)) };
        present(unsafe { find(node, key.as_ptr()) })
    }

    /// # Safety
    /// Supply a live visual returned by the current traversal.
    pub(in crate::player) unsafe fn framework(&self, node: usize) -> Result<Option<usize>> {
        let ty: unsafe extern "C" fn(usize) -> usize =
            unsafe { transmute(self.peer(0x45cdd30, 0x45b3910)) };
        let cast: unsafe extern "C" fn(usize, usize) -> usize =
            unsafe { transmute(self.peer(0x45f3ca0, 0x45d9880)) };
        let class = present(unsafe { ty(0) })?;
        let element = unsafe { cast(class, node) };
        Ok((element != 0).then_some(element))
    }

    /// # Safety
    /// The node must be a live visual from this traversal. Never use
    /// collection indices as visual indices, which may be permuted.
    pub(in crate::player) unsafe fn children(&self, node: usize) -> Result<Vec<usize>> {
        let (n, child) = unsafe { self.visual_slots(node)? };
        require(n <= 1024)?;
        (0..n).map(|i| present(unsafe { child(node, i) })).collect()
    }

    /// # Safety
    /// Borrow the returned method only with this live visual in this callback.
    pub(super) unsafe fn visual_slots(&self, node: usize) -> Result<(u32, Child)> {
        // Borrow both adjacent virtual slots from this live visual while the
        // predicate lock is held. No table or method survives the traversal.
        let slots = copy::<16>(self.word(node, 0)?, 0x70)?;
        let count: unsafe extern "C" fn(usize) -> u32 =
            unsafe { transmute(self.checked_method(wide(&slots, 0))?) };
        let n = unsafe { count(node) };
        let child: unsafe extern "C" fn(usize, u32) -> usize =
            unsafe { transmute(self.checked_method(wide(&slots, 8))?) };
        Ok((n, child))
    }

    /// # Safety
    /// Supply a live dependency object and its verified property slot and width.
    pub(in crate::player) unsafe fn prop(
        &self,
        widget: usize,
        slot: usize,
        size: u32,
    ) -> Result<usize> {
        let key = present(self.word(slot, 0)?)?;
        let get: unsafe extern "C" fn(usize, usize, u32) -> usize =
            unsafe { transmute(self.peer(0x4608fa0, 0x45eeb80)) };
        present(unsafe { get(widget, key, size) })
    }

    /// # Safety
    /// Supply a live FrameworkElement from this traversal.
    pub(in crate::player) unsafe fn data_context(&self, fe: usize) -> Result<usize> {
        let read: unsafe extern "C" fn(usize) -> usize =
            unsafe { transmute(self.peer(0x45c48f0, 0x45aa4d0)) };
        present(unsafe { read(fe) })
    }

    /// # Safety
    /// Supply a live UIElement from this traversal.
    pub(in crate::player) unsafe fn visible(&self, fe: usize) -> bool {
        let read: unsafe extern "C" fn(usize) -> u8 =
            unsafe { transmute(self.peer(0x45f6320, 0x45dbf00)) };
        unsafe { read(fe) != 0 }
    }

    /// # Safety
    /// Supply a live UIElement from this traversal.
    pub(in crate::player) unsafe fn enabled(&self, fe: usize) -> bool {
        let read: unsafe extern "C" fn(usize) -> u8 =
            unsafe { transmute(self.peer(0x45f5fe0, 0x45dbbc0)) };
        unsafe { read(fe) != 0 }
    }

    /// # Safety
    /// Supply a live FrameworkElement from this traversal.
    unsafe fn name_ptr(&self, fe: usize) -> *const i8 {
        let get: unsafe extern "C" fn(usize) -> *const i8 =
            unsafe { transmute(self.peer(0x45c5070, 0x45aac50)) };
        unsafe { get(fe) }
    }

    /// # Safety
    /// Supply a live FrameworkElement from this traversal.
    pub(in crate::player) unsafe fn name(&self, fe: usize) -> Result<String> {
        let text = unsafe { self.name_ptr(fe) };
        if text.is_null() {
            return Ok(String::new());
        }
        Ok(unsafe { CStr::from_ptr(text) }
            .to_string_lossy()
            .into_owned())
    }

    /// Inspect at most `limit` bytes plus the terminator. The callback cannot
    /// keep the engine string. Longer names need no allocation or full scan.
    ///
    /// # Safety
    /// Supply a live FrameworkElement from this traversal.
    pub(super) unsafe fn with_name<T>(
        &self,
        fe: usize,
        limit: usize,
        inspect: impl FnOnce(&[u8]) -> T,
    ) -> Option<T> {
        let text = unsafe { self.name_ptr(fe) }.cast::<u8>();
        if text.is_null() {
            return Some(inspect(&[]));
        }
        // SAFETY: the getter returns a terminated string. Stop at its first NUL.
        let len = (0..=limit).find(|&i| unsafe { *text.add(i) == 0 })?;
        Some(inspect(unsafe { std::slice::from_raw_parts(text, len) }))
    }

    /// # Safety
    /// Supply a live Noesis component from this traversal.
    pub(in crate::player) unsafe fn class(&self, obj: usize) -> Result<usize> {
        let class: unsafe extern "C" fn(usize) -> usize =
            unsafe { transmute(self.method(obj, 0x10)?) };
        present(unsafe { class(obj) })
    }

    /// # Safety
    /// Supply a live Noesis component from this traversal. Only a genuine
    /// TypeClass can provide a valid symbol for the game's string lookup.
    pub(in crate::player) unsafe fn class_name(&self, obj: usize) -> Result<String> {
        let ty = unsafe { self.class(obj)? };
        let symbol = u32::from_le_bytes(copy(ty, 8)?);
        let get: unsafe extern "C" fn(u32) -> *const i8 =
            unsafe { transmute(self.peer(0x45f18f0, 0x45d74d0)) };
        let text = unsafe { get(symbol) };
        require(!text.is_null())?;
        Ok(unsafe { CStr::from_ptr(text) }
            .to_string_lossy()
            .into_owned())
    }

    /// # Safety
    /// Supply a current visual from the locked page.
    pub(super) unsafe fn label(&self, node: usize, dc: usize) -> Result<String> {
        // SAFETY: caller supplies a current visual under the locked page.
        // ck:383 returns a borrowed, NUL-terminated string. Copy it before
        // calling another getter or releasing the UI.
        unsafe {
            require(self.class_name(node)? == "TextBlock" && self.data_context(node)? == dc)?;
            let get: unsafe extern "C" fn(usize) -> *const u8 =
                transmute(self.peer(0x4668150, 0x464dd30));
            Self::copy_text(get(node), 1024)
        }
    }

    /// Copy a borrowed Noesis string without truncation or lossy conversion.
    ///
    /// # Safety
    /// A non-null pointer must remain readable through its NUL terminator.
    pub(super) unsafe fn copy_text(ptr: *const u8, limit: usize) -> Result<String> {
        require(!ptr.is_null())?;
        let len = (0..=limit)
            .find(|&i| unsafe { *ptr.add(i) == 0 })
            .ok_or(Error::Capacity)?;
        std::str::from_utf8(unsafe { std::slice::from_raw_parts(ptr, len) })
            .map(str::to_owned)
            .map_err(|_| Error::Unavailable)
    }

    pub(in crate::player) fn page(&self, name: &str) -> Result<Option<usize>> {
        let mut result = None;
        // SAFETY: the current callback owns the root and its visuals.
        unsafe {
            for child in self.children(self.root)? {
                if let Some(fe) = self.framework(child)?
                    && self.visible(fe)
                    && self.name(fe)? == name
                    && result.replace(fe).is_some()
                {
                    return Err(Error::Ambiguous);
                }
            }
        }
        Ok(result)
    }
}

// A witness for comparison inside a single bounded read. No address is
// retained between callbacks, even if the entity has the same UUID.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Selection {
    id: u16,
    local: usize,
    ui: usize,
    selected: usize,
    list: usize,
    current: usize,
}

fn wide(bytes: &[u8], at: usize) -> usize {
    usize::from_le_bytes(bytes[at..at + 8].try_into().unwrap())
}
fn word32(bytes: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(bytes[at..at + 4].try_into().unwrap())
}

fn validate_owner(
    user: u32,
    expected: u32,
    actor: usize,
    expected_actor: u64,
    dialog: usize,
) -> Result<()> {
    if user != expected || actor as u64 != expected_actor {
        return Err(Error::NotControlled);
    }
    if dialog != 0 {
        return Err(Error::Busy);
    }
    Ok(())
}

fn selection(
    source: &impl Source,
    proof: world::Inspection,
    generation: u64,
    target: Target,
    player: u32,
) -> client::Result<Selection> {
    let (actor, local) = sample_local(source, proof, generation)?;
    if actor.uuid != target.uuid || actor.instance != target.instance || actor.player != player {
        return Err(Error::NotControlled.into());
    }
    read_model(
        source,
        proof.base,
        proof.party,
        local,
        target.instance,
        player,
    )
}

fn read_model(
    source: &impl Source,
    base: u64,
    image: super::Layout,
    local: u64,
    actor: u64,
    player: u32,
) -> client::Result<Selection> {
    let layout = dialogue::Layout::for_image(image.image)?;
    let header = |at: u64, pair: [u64; 2], length| -> client::Result<Vec<u8>> {
        let bytes = source.at(at, 0, length)?;
        require(
            wide(&bytes, 0) as u64 == base + pair[0] && wide(&bytes, 0x10) as u64 == base + pair[1],
        )?;
        Ok(bytes)
    };
    let data = header(local, layout.player, 0x6c0)?;
    let selected = wide(&data, 0x6b8);
    let character = header(selected as u64, layout.character, 0x428)?;
    let props = header(wide(&character, 0x420) as u64, layout.properties, 0x9b8)?;
    validate_owner(
        word32(&data, 0x140),
        player,
        wide(&character, 0xa8),
        actor,
        wide(&props, 0x9b0),
    )?;
    let id = u16::from_le_bytes(data[0x128..0x12a].try_into()?);
    let ui = wide(&data, 0x2d8);
    let vk = image == super::VULKAN;
    let ui_data = header(
        ui as u64,
        if vk {
            [0x55a18e0, 0x55a1908]
        } else {
            [0x558cd10, 0x558cd38]
        },
        0x710,
    )?;
    // CurrentContainer, AllowInteraction and ShowHud are independent.
    require(
        wide(&ui_data, 0x700) == ui
            && wide(&ui_data, 0x6f8) as u64 == base + if vk { 0x55a13a0 } else { 0x558c7c0 },
    )?;
    for offset in [0x348, 0x6d8] {
        require(
            wide(&ui_data, offset - 8) == ui
                && wide(&ui_data, offset - 16) as u64
                    == base + if vk { 0x5574860 } else { 0x555fc48 },
        )?;
        require(ui_data[offset] == 1)?;
    }
    let current = wide(&ui_data, 0x708);
    let list = wide(&data, 0x560);
    let collection = source.at(list as u64, 0, 0x28)?;
    let count = word32(&collection, 0x20);
    require(count <= word32(&collection, 0x24))?;
    match count {
        0 => require(current == 0)?,
        1 => require(
            current != 0 && source.ptr(wide(&collection, 0x18) as u64, 0)? == current as u64,
        )?,
        _ => return Err(Error::Ambiguous.into()),
    }
    Ok(Selection {
        id,
        local: local as usize,
        ui,
        selected,
        list,
        current,
    })
}

fn read_selection(actor: Target, player: u32) -> Result<Selection> {
    let (_, value, _, _) = observe(Some(actor.world), |source, proof, generation| {
        Ok(unchanged(
            selection(source, proof, generation, actor, player)?,
            selection(source, proof, generation, actor, player)?,
        )?)
    })?;
    Ok(value)
}

/// Before submitting, an existing or ambiguous selection is never a fresh result.
pub(in crate::player) fn eligible(actor: Target, player: u32, container: Target) -> Result<()> {
    unchanged(actor.world, container.world)?;
    if read_selection(actor, player)?.current != 0 {
        return Err(Error::Busy);
    }
    Ok(())
}

#[derive(Debug, PartialEq, Eq)]
struct Contents {
    selected: usize,
    grid_context: usize,
    inventory: usize,
}

impl Contents {
    fn matches(&self, current: usize, loot: usize) -> bool {
        current != 0
            && loot != 0
            && self.selected == current
            && self.grid_context == current
            && self.inventory == loot
    }
}

impl Ui {
    // ck:513 and ck:515. A widget reference carries the local player ID,
    // which is distinct from the user's ID in the client party component.
    unsafe fn game(&self, dc: usize, selection: Selection) -> Result<usize> {
        let game = present(self.word(dc, 0x240)?)?;
        require(self.word(game, 8)? != 0 && u16::from_le_bytes(copy(dc, 0x1c8)?) == selection.id)?;
        let lookup: unsafe extern "C" fn(usize, usize) -> usize =
            unsafe { transmute(self.peer(0x1301a60, 0x1300a00)) };
        require(unsafe { lookup(game, dc + 0x1c8) } == selection.local)?;
        Ok(game)
    }

    fn hotbar(&self, selection: Selection) -> Result<Owner> {
        let page = self.page("HotBar")?.ok_or(Error::Unavailable)?;
        // SAFETY: a freshly enumerated visible HotBar with the stock DC.
        unsafe {
            let dc = self.data_context(page)?;
            require(self.word(dc, 0)? == self.peer(0x55fd0a0, 0x55e8480))?;
            let game = self.game(dc, selection)?;
            Ok(Owner {
                id: selection.id,
                game,
                local: selection.local,
                ui: selection.ui,
                selected: selection.selected,
            })
        }
    }

    pub(super) fn keyboard_player(&self, actor: Target, player: u32) -> Result<u16> {
        unchanged(actor.world, self.generation)?;
        Ok(read_selection(actor, player)?.id)
    }

    pub(in crate::player) fn owner(&self, actor: Target, player: u32) -> Result<Owner> {
        unchanged(actor.world, self.generation)?;
        self.hotbar(read_selection(actor, player)?)
    }

    /// HotBar is retained but hidden below a player-owned modal state.
    /// Authenticate the game object via the stock model before looking up
    /// the local player selected by the active widget.
    pub(super) fn modal_owner(
        &self,
        actor: Target,
        player: u32,
        hotbar: usize,
        context: usize,
    ) -> Result<u16> {
        unchanged(actor.world, self.generation)?;
        let selection = read_selection(actor, player)?;
        require(selection.current == 0)?;
        // SAFETY: caller obtained both live widget contexts in this callback.
        unsafe {
            let dc = self.data_context(hotbar)?;
            require(self.word(dc, 0)? == self.peer(0x55fd0a0, 0x55e8480))?;
            let game = self.game(dc, selection)?;
            require(self.word(context, 0x240)? == game && self.game(context, selection)? == game)?;
        }
        Ok(selection.id)
    }

    pub(in crate::player) fn active(
        &self,
        actor: Target,
        player: u32,
        container: Target,
    ) -> Result<bool> {
        unchanged(container.world, actor.world)?;
        unchanged(actor.world, self.generation)?;
        let selection = read_selection(actor, player)?;
        let current = selection.current;
        let Some(page) = self.page("ContainerWidget")? else {
            return Ok(false);
        };
        if current == 0 {
            return Ok(false);
        }
        let owner = self.hotbar(selection)?;
        // SAFETY: only direct children of the current root and their live
        // contexts. Compare ownership before following any model pointer.
        unsafe {
            require(self.class_name(page)? == "ls.UIWidget")?;
            let closing = self.prop(page, self.peer(0x62274a8, 0x5f9e218), 1)?;
            if self.flag(closing, 0)? || !self.enabled(page) {
                return Ok(false);
            }
            let dc = self.data_context(page)?;
            require(self.class_name(dc)? == "gui::DCContainerInventory")?;
            require(self.game(dc, selection)? == owner.game)?;
            let contents = self.contents(page, dc)?;
            if contents.grid_context != current || contents.selected != current {
                return Ok(false);
            }
            // The live grid owns this DataContext. EntityUUID is the
            // 36-byte heap-backed canonical UUID string on both images.
            require(self.class_name(current)? == "ls.VMItem")?;
            let uuid = copy::<16>(current, 0x70)?;
            require(word32(&uuid, 0) == 36 && uuid[7] == 0 && word32(&uuid, 4) >= 36)?;
            let text = copy::<37>(wide(&uuid, 8), 0)?;
            require(text[36] == 0)?;
            if self.word(current, 0xa8)? as u64 != container.instance
                || text[..36] != *container.uuid().as_bytes()
            {
                return Ok(false);
            }
            require(
                self.word(current, 0x3a0)? == current
                    && self.word(current, 0x398)? == self.peer(0x55a3cd8, 0x558f100),
            )?;
            let loot = self.word(current, 0x3a8)?;
            if !contents.matches(current, loot) {
                return Ok(false);
            }
            require(self.class_name(loot)? == "ls.VMInventory")?;
        }
        unchanged(selection, read_selection(actor, player)?)?;
        Ok(true)
    }

    unsafe fn contents(&self, page: usize, dc: usize) -> Result<Contents> {
        let mut stack = vec![page];
        let mut selected = None;
        let mut grid = None;
        // Walk the realized content of this page only. Never treat an
        // incomplete walk as absence or stop at the first matching name.
        let mut visited = 0;
        while let Some(node) = stack.pop() {
            visited += 1;
            require(visited + stack.len() <= 4096)?;
            // SAFETY: every visual is reached from the current UI tree.
            unsafe {
                if let Some(fe) = self.framework(node)?
                    && self.visible(fe)
                {
                    match self.name(fe)?.as_str() {
                        "MainList" => {
                            if selected.is_some() {
                                return Err(Error::Ambiguous);
                            }
                            require(
                                self.class_name(fe)? == "ListBox" && self.data_context(fe)? == dc,
                            )?;
                            let get: unsafe extern "C" fn(usize) -> usize =
                                transmute(self.peer(0x4657cf0, 0x463d8d0));
                            let items = present(get(fe))?;
                            let header = copy::<8>(items, 0x20)?;
                            require(word32(&header, 0) == 1 && word32(&header, 4) >= 1)?;
                            selected = Some(present(self.word(self.word(items, 0x18)?, 0)?)?);
                        }
                        "ContainerGrid" => {
                            if grid.is_some() {
                                return Err(Error::Ambiguous);
                            }
                            require(self.class_name(fe)? == "ls.LSGrid")?;
                            let property = self.prop(fe, self.peer(0x62273d8, 0x5f9e030), 8)?;
                            grid = Some((self.data_context(fe)?, self.word(property, 0)?));
                        }
                        _ => {}
                    }
                }
                stack.extend(self.children(node)?);
            }
        }
        let (grid_context, inventory) = grid.ok_or(Error::Unavailable)?;
        Ok(Contents {
            selected: selected.ok_or(Error::Unavailable)?,
            grid_context,
            inventory,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LOCAL: u64 = 0x10000;
    const CHARACTER: u64 = 0x11000;
    const PROPS: u64 = 0x12000;
    const UI: u64 = 0x13000;
    const LIST: u64 = 0x14000;
    const ROW: u64 = 0x15000;
    const ITEM: u64 = 0x16000;
    const HERO: u64 = 0x2100_0001_0000_3abc;

    struct Fixture(Vec<u8>);
    impl Source for Fixture {
        fn read(&self, at: u64, len: usize) -> client::Result<Vec<u8>> {
            let index = at.checked_sub(LOCAL).ok_or("underflow")? as usize;
            Ok(self.0.get(index..index + len).ok_or("range")?.to_vec())
        }
    }
    impl Fixture {
        fn put(&mut self, base: u64, off: usize, value: u64) {
            let pos = (base - LOCAL) as usize + off;
            self.0[pos..pos + 8].copy_from_slice(&value.to_le_bytes());
        }
        fn open(image: super::super::Layout) -> Self {
            let mut f = Self(vec![0; 0x6000]);
            let layout = dialogue::Layout::for_image(image.image).unwrap();
            let (ui, wrapper, flag) = if image == super::super::VULKAN {
                ([0x55a18e0, 0x55a1908], 0x55a13a0, 0x5574860)
            } else {
                ([0x558cd10, 0x558cd38], 0x558c7c0, 0x555fc48)
            };
            for (base, vt) in [
                (LOCAL, layout.player),
                (CHARACTER, layout.character),
                (PROPS, layout.properties),
                (UI, ui),
            ] {
                f.put(base, 0, vt[0]);
                f.put(base, 16, vt[1]);
            }
            f.put(LOCAL, 0x128, 1);
            f.put(LOCAL, 0x140, 7);
            f.put(LOCAL, 0x6b8, CHARACTER);
            f.put(LOCAL, 0x2d8, UI);
            f.put(LOCAL, 0x560, LIST);
            f.put(CHARACTER, 0xa8, HERO);
            f.put(CHARACTER, 0x420, PROPS);
            for off in [0x348, 0x6d8] {
                f.put(UI, off - 16, flag);
                f.put(UI, off - 8, UI);
                f.put(UI, off, 1);
            }
            f.put(UI, 0x6f8, wrapper);
            f.put(UI, 0x700, UI);
            f.put(UI, 0x708, ITEM);
            f.put(LIST, 0x18, ROW);
            f.put(LIST, 0x20, (1 << 32) | 1);
            f.put(ROW, 0, ITEM);
            f
        }
        fn sample(&self, image: super::super::Layout) -> Result<Selection> {
            read_model(self, 0, image, LOCAL, HERO, 7).map_err(super::super::failure)
        }
    }

    #[test]
    fn live_selection_needs_one_user_one_full_handle_and_no_dialogue() {
        for image in [super::super::VULKAN, super::super::DX11] {
            let mut fixture = Fixture::open(image);
            let model = fixture.sample(image).unwrap();
            assert_eq!((model.id, model.current), (1, ITEM as usize));
            fixture.put(PROPS, 0x9b0, 0x18000);
            assert_eq!(fixture.sample(image), Err(Error::Busy));
            fixture.put(PROPS, 0x9b0, 0);
            fixture.put(LOCAL, 0x140, 1);
            assert_eq!(fixture.sample(image), Err(Error::NotControlled));
            fixture.put(LOCAL, 0x140, 7);
            fixture.put(CHARACTER, 0xa8, HERO ^ (1 << 32));
            assert_eq!(fixture.sample(image), Err(Error::NotControlled));
        }
    }

    #[test]
    fn old_or_ambiguous_collection_never_confirms_new_content() {
        let image = super::super::VULKAN;
        let mut fixture = Fixture::open(image);
        fixture.put(LIST, 0x20, (2 << 32) | 2);
        assert_eq!(fixture.sample(image), Err(Error::Ambiguous));
        fixture.put(LIST, 0x20, (1 << 32) | 1);
        fixture.put(ROW, 0, ITEM + 8);
        assert_eq!(fixture.sample(image), Err(Error::Unavailable));
        fixture.put(LIST, 0x20, 0);
        assert_eq!(fixture.sample(image), Err(Error::Unavailable));
        fixture.put(UI, 0x708, 0);
        let baseline = fixture.sample(image).unwrap();
        assert_eq!(baseline.current, 0);
        fixture.put(UI, 0x700, UI + 8);
        assert_eq!(fixture.sample(image), Err(Error::Unavailable));
    }

    #[test]
    fn grid_must_belong_to_selected_item_and_exact_loot_inventory() {
        let mut content = Contents {
            selected: 1,
            grid_context: 1,
            inventory: 3,
        };
        assert!(content.matches(1, 3));
        assert!(!content.matches(1, 4));
        assert!(!content.matches(2, 3));
        content.selected = 2;
        assert!(!content.matches(1, 3));
        assert!(!content.matches(2, 3));
        content.grid_context = 2;
        content.inventory = 0;
        assert!(!content.matches(2, 0));
    }
}
