//! Resolve both stock YesNoDecision commands in the owning Noesis callback.
//! Only the button selected by the caller can be invoked.
use super::*;
use container_ui::{Ui, copy};
use std::mem::transmute;
type Result<T> = std::result::Result<T, Error>;
fn require(ok: bool) -> Result<()> {
    ok.then_some(()).ok_or(Error::Unavailable)
}
fn int(at: usize, offset: usize) -> Result<u32> {
    Ok(u32::from_le_bytes(copy(at, offset)?))
}

#[derive(PartialEq)]
pub(super) struct Button {
    node: usize,
    click: usize,
    command: usize,
    param: usize,
}
impl Button {
    // SAFETY: only on this predicate callback after immediate revalidation.
    pub(super) unsafe fn invoke(self) {
        let f: unsafe extern "C" fn(usize) = unsafe { transmute(self.click) };
        unsafe { f(self.node) }
    }
}

fn button(
    ui: &Ui,
    node: usize,
    page: usize,
    param: [usize; 3],
    accept: bool,
) -> Result<(Button, bool)> {
    let p = |v, d| ui.peer(v, d);
    let (primary, interface, handler, click) = if accept {
        (
            p(0x53414a8, 0x532c708),
            p(0x53419f8, 0x532cc58),
            p(0x1767fc0, 0x1766f50),
            p(0x469f540, 0x4685120),
        )
    } else {
        (
            p(0x56d6208, 0x56c16e0),
            p(0x56d66b8, 0x56c15f0),
            p(0x1768270, 0x1767200),
            p(0x2125d00, 0x2124d10),
        )
    };
    let src = node.checked_add(0x278).ok_or(Error::Unavailable)?;
    require(
        ui.word(node, 0)? == primary
            && ui.word(src, 0)? == interface
            && ui.word(primary, 0x478)? == click,
    )?;
    let interactive = unsafe {
        let hit_test = ui.prop(node, ui.peer(0x62034f8, 0x5f7a1e8), 1)?;
        ui.visible(node) && ui.enabled(node) && ui.byte(hit_test, 0)? == 1
    };
    let get = |slot, address| -> Result<usize> {
        require(ui.word(interface, slot)? == address)?;
        let f: unsafe extern "C" fn(usize) -> usize = unsafe { transmute(address) };
        Ok(unsafe { f(src) })
    };
    let command = get(0x30, p(0x469aca0, 0x4680880))?;
    let arg = get(0x38, p(0x469ad60, 0x4680940))?;
    require(get(0x40, p(0x469add0, 0x46809b0))? == 0)?;
    let vt = ui.word(command, 0)?;
    let can = p(0x211a6a0, 0x2119780);
    require(
        vt == p(0x56d3918, 0x56becd8)
            && ui.word(vt, 0x38)? == can
            && ui.word(vt, 0x40)? == p(0x211a6f0, 0x21197d0)
            && ui.word(command, 0x28)? == page + 0x40
            && ui.word(command, 0x58)? == page
            && ui.word(command, 0x60)? == handler
            && int(command, 0x68)? == 0,
    )?;
    let [event, observer, row] = param;
    if accept {
        require(
            ui.word(arg, 0)? == p(0x56ebb08, 0x56d6ea8)
                && int(arg, 0x18)? == 2
                && ui.word(primary, 0x498)? == p(0x469f3b0, 0x4684f90),
        )?;
        let pair = ui.word(arg, 0x10)?;
        require(ui.word(pair, 0)? == row && ui.word(pair, 8)? == observer)?;
        let checked: unsafe extern "C" fn(usize) -> usize =
            unsafe { transmute(p(0x469f1f0, 0x4684dd0)) };
        require(copy::<2>(unsafe { checked(node) }, 0)? == [1, 0])?;
    } else {
        require(arg == event)?;
    }
    let can: unsafe extern "C" fn(usize, usize) -> u8 = unsafe { transmute(can) };
    let ready = interactive && unsafe { can(command, arg) } == 1;
    Ok((
        Button {
            node,
            click,
            command,
            param: arg,
        },
        ready,
    ))
}

fn controls(ui: &Ui, page: usize) -> Result<[usize; 7]> {
    const NAMES: [&str; 7] = [
        "EventRoot",
        "InterruptorRoot",
        "ReactButton",
        "DoNotReactButton",
        "AcceptReactButton",
        "MainPlayer",
        "portrait",
    ];
    let mut found = [0; 7];
    let mut stack = vec![page];
    let mut budget = 4096usize;
    while let Some(node) = stack.pop() {
        budget = budget.checked_sub(1).ok_or(Error::Capacity)?;
        // SAFETY: root and each descendant come from this live visual tree.
        unsafe {
            if let Some(fe) = ui.framework(node)? {
                let name = ui.name(fe)?;
                if let Some(i) = NAMES.iter().position(|n| *n == name)
                    && std::mem::replace(&mut found[i], fe) != 0
                {
                    return Err(Error::Ambiguous);
                }
            }
            stack.extend(ui.children(node)?);
            if stack.len() > budget {
                return Err(Error::Capacity);
            }
        }
    }
    require(!found.contains(&0))?;
    Ok(found)
}

type Shown = Result<[bool; 2]>;
type Sample = (Question, [Option<Button>; 2], Shown);
fn read(ui: &Ui, q: Question) -> Result<Sample> {
    let page = ui.page("ReactionDecisionPopup")?.ok_or(Error::Stale)?;
    // SAFETY: data contexts and properties are borrowed only during traversal.
    unsafe {
        require(ui.class_name(page)? == "ls.UIWidget")?;
        for child in ui.children(ui.root())? {
            if let Some(other) = ui.framework(child)?
                && other != page
                && ui.visible(other)
                && ui.class_name(other)? == "ls.UIWidget"
                && ui.byte(ui.prop(other, ui.peer(0x62274a0, 0x5f9e210), 1)?, 0)? != 0
            {
                return Err(Error::Busy);
            }
        }
        for slot in [ui.peer(0x62274a0, 0x5f9e210), ui.peer(0x62274a8, 0x5f9e218)] {
            require(ui.byte(ui.prop(page, slot, 1)?, 0)? == 0)?;
        }
        let dc = ui.data_context(page)?;
        require(ui.word(dc, 0)? == ui.peer(0x56030e0, 0x55ee498))?;
        let [ev, root, yes, no, multi, main, portrait] = controls(ui, page)?;
        require(!ui.visible(multi) && !ui.enabled(multi))?;
        let event = ui.data_context(ev)?;
        let observer = ui.data_context(root)?;
        let row = ui.data_context(yes)?;
        let actor = ui.data_context(portrait)?;
        let player = ui.data_context(main)?;
        require(
            ui.word(event, 0)? == ui.peer(0x55c0228, 0x55ab610)
                && ui.word(observer, 0)? == ui.peer(0x55c0590, 0x55ab9b0)
                && ui.word(row, 0)? == ui.peer(0x55bfee0, 0x55ab300)
                && ui.word(player, 0)? == ui.peer(0x55a3e50, 0x558f280)
                && ui.word(actor, 0)? == ui.peer(0x5597e50, 0x5583280),
        )?;
        let props = ui.word(actor, 0x420)?;
        let local = u16::from_le_bytes(copy(dc, 0x1c8)?);
        require(
            ui.word(props, 0)? == ui.peer(0x559a9a8, 0x5585da0)
                && ui.word(player, 0x6b8)? == actor
                && ui.word(observer, 0x48)? == actor
                && ui.word(event, 0xb8)? == actor
                && ui.word(row, 0x60)? == observer
                && ui.word(ui.word(row, 0x80)?, 0)? == ui.peer(0x55bfd38, 0x55ab158)
                && int(player, 0x148)? == u32::from(local)
                && int(props, 0x9e8)? == u32::from(local),
        )?;
        let shared = ui.word(event, 0x158)?;
        let choice = ui.word(row, 0x90)?;
        let source = ui.word(observer, 0xd0)?;
        require(
            shared == ui.word(observer, 0xd8)?
                && shared == ui.word(row, 0x98)?
                && source == ui.word(actor, 0xa8)?,
        )?;
        let mut verified = data::join(q, shared as u64, choice as u64, source as u64, player)?;
        require(
            int(player, 0x140)? == verified.offer.player
                && int(props, 0x8f0)? == verified.offer.player,
        )?;
        let param = [event, observer, row];
        let accept = button(ui, yes, dc, param, true);
        let decline = button(ui, no, dc, param, false);
        // GetIsVisible includes inherited visibility. A disabled row may
        // still be presented. Never infer its role from its name alone.
        let shown = super::view::controls(
            [ui.visible(yes), ui.visible(no)],
            [accept.is_ok(), decline.is_ok()],
            ui.visible(ev) && ui.visible(main) && ui.visible(root) && ui.visible(portrait),
        );
        let eligible =
            |result: Result<(Button, bool)>| result.ok().and_then(|(b, ready)| ready.then_some(b));
        let accept = eligible(accept);
        let decline = eligible(decline);
        availability(
            &mut verified.offer,
            ui.visible(yes) && ui.enabled(yes),
            accept.is_some(),
            decline.is_some(),
        );
        Ok((verified, [accept, decline], shown))
    }
}

pub(super) fn availability(
    o: &mut ReactionOffer,
    visible_enabled: bool,
    accept: bool,
    decline: bool,
) {
    o.available = u8::from(visible_enabled);
    o.accept_reason = match (o.available, accept, o.cost_state) {
        (0, _, _) | (_, false, _) => ANSWER_UNAVAILABLE,
        (_, _, COST_UNSUPPORTED) => ANSWER_UNSUPPORTED_RESOURCE,
        (_, _, COST_UNKNOWN) => ANSWER_UNKNOWN_COST,
        _ if o.action_name().is_none() => ANSWER_UNKNOWN_ACTION,
        _ if o.points < o.cost => ANSWER_INSUFFICIENT,
        _ => ANSWER_ALLOWED,
    };
    o.decline_reason = if decline {
        ANSWER_ALLOWED
    } else {
        ANSWER_UNAVAILABLE
    };
}

pub(super) fn inspect(
    pred: usize,
    q: Question,
    decision: Option<u8>,
) -> Result<(Question, Option<Button>, Shown)> {
    let ui = unsafe { Ui::from_pred(pred)? };
    let sample = read(&ui, q)?;
    let Some(decision) = decision else {
        return Ok((sample.0, None, sample.2));
    };
    let (verified, [yes, no], shown) = unchanged(sample, read(&ui, q)?)?;
    let selected = match decision {
        ACCEPT => yes,
        DECLINE => no,
        _ => return Err(Error::Invalid),
    };
    Ok((verified, selected, shown))
}
