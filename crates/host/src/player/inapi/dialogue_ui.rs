//! Steam 27290467 keyboard dialogue. All UI borrows are confined to the
//! locked predicate callback. Stored addresses only participate in equality.
use super::{
    Error, Target,
    container_ui::{Ui, copy},
    dialogue, observe, sample_local, unchanged, world,
};
use gatekit_sdk::inapi::{
    ActiveRoll, Dialogue, DialogueAnswer, DialogueCommand, RollAction, RollResult,
};
use std::mem::transmute;

mod controls;
mod labels;
mod nodes;
mod roll;
type Id = [u8; 16];
type Result<T> = std::result::Result<T, Error>;

fn require(ok: bool) -> Result<()> {
    ok.then_some(()).ok_or(Error::Unavailable)
}
fn dword(x: usize, offset: usize) -> Result<u32> {
    Ok(u32::from_le_bytes(copy(x, offset)?))
}
fn body(ui: &Ui, x: usize, off: usize) -> Result<String> {
    let n = dword(x, off)? as usize;
    let cap = (dword(x, off + 4)? & 0xffffff) as usize;
    let inline = ui.flag(x, off + 7)?;
    require(n <= cap && n <= 16384 && (!inline || cap == 23))?;
    let data = if inline {
        x.checked_add(off + 8).ok_or(Error::Unavailable)?
    } else {
        ui.word(x, off + 8)?
    };
    let mut bytes = vec![0; n + 1];
    require(
        data >= 65536
            && world::local(data, &mut bytes)
            && bytes.pop() == Some(0)
            && !bytes.contains(&0),
    )?;
    String::from_utf8(bytes).map_err(|_| Error::Unavailable)
}

#[derive(Clone, PartialEq, Default)]
struct Route {
    page: usize,
    dc: usize,
    vm: usize,
    instance: usize,
    rows: Vec<usize>,
    buttons: Vec<usize>,
    skip: usize,
    roll: roll::Binding,
}

#[derive(Clone, PartialEq)]
pub(super) struct Snapshot {
    pub(super) value: Dialogue,
    route: Route,
}

#[cfg(test)]
pub(super) fn fixture(value: Dialogue) -> Snapshot {
    Snapshot {
        value,
        route: Route::default(),
    }
}

fn participant(ui: &Ui, dc: usize) -> Result<(Target, u32, usize, dialogue::Layout, usize)> {
    let (world, (actor, local, image), _, _) = observe(None, |src, proof, generation| {
        let (actor, local) = sample_local(src, proof, generation)?;
        Ok((actor, local as usize, proof.party.image))
    })?;
    let layout = dialogue::Layout::for_image(image).map_err(|_| Error::Unavailable)?;
    let game = ui.word(dc, 0x240)?;
    require(ui.word(game, 8)? != 0)?;
    // SAFETY: ck:515, current widget context and its own PlayerId.
    let find: unsafe extern "C" fn(usize, usize) -> usize =
        unsafe { transmute(ui.peer(0x1301a60, 0x1300a00)) };
    let selected = ui.word(local, 0x6b8)?;
    let props = ui.word(selected, 0x420)?;
    if unsafe { find(game, dc + 0x1c8) } != local
        || copy::<2>(local, 0x128)? != copy(dc, 0x1c8)?
        || dword(local, 0x140)? != actor.player
        || dword(props, 0x8f0)? != actor.player
        || ui.word(selected, 0xa8)? as u64 != actor.instance
    {
        return Err(Error::NotControlled);
    }
    header(ui, props, layout.properties)?;
    let vm = ui.word(props, 0x9b0)?;
    header(ui, vm, layout.vm)?;
    Ok((
        Target {
            world,
            uuid: actor.uuid,
            instance: actor.instance,
        },
        actor.player,
        vm,
        layout,
        props,
    ))
}

fn header(ui: &Ui, p: usize, tables: [u64; 2]) -> Result<()> {
    require(
        ui.word(p, 0)? == ui.base() + tables[0] as usize
            && ui.word(p, 16)? == ui.base() + tables[1] as usize,
    )
}

struct Foreground {
    page: usize,
    roll: bool,
    modal: bool,
    interactive: bool,
    tutorial: Option<usize>,
}

pub(super) fn sample(ui: &Ui) -> Result<Option<Snapshot>> {
    let Some(Foreground {
        page,
        roll,
        modal,
        interactive,
        tutorial,
    }) = controls::foreground(ui)?
    else {
        return Ok(None);
    };
    // SAFETY: visible UIWidget under the locked root.
    let dc = unsafe { ui.data_context(page)? };
    require(
        ui.word(dc, 0)?
            == if roll {
                ui.peer(0x55c98a0, 0x55b4cb8)
            } else {
                ui.peer(0x5600268, 0x55eb688)
            },
    )?;
    let (actor, player, vm, layout, props) = participant(ui, dc)?;
    let key = dword(vm, 0x340)?;
    require(key <= i32::MAX as u32)?;
    let instance = nodes::instance(ui, key)?;
    let node = nodes::current(ui, instance)?;
    let mut value = Dialogue {
        revision: 0,
        actor,
        player,
        instance: key as i32,
        node,
        show_answers: !roll && ui.flag(vm, 0x300)?,
        can_skip: false,
        modal,
        roll,
        check: None,
        text: body(ui, vm, 0xa8)?,
        answers: Vec::new(),
    };
    let mut route = Route {
        page,
        dc,
        vm,
        instance,
        ..Route::default()
    };
    if roll {
        if let Ok((check, binding)) = roll::read(ui, &route, props, modal, interactive, tutorial) {
            value.check = Some(check);
            route.roll = binding;
        }
    } else {
        require(ui.word(dc, 0x878)? == vm)?;
        let list = ui.word(vm, 0xf8)?;
        header(ui, list, layout.list)?;
        let n = dword(list, 0x20)? as usize;
        require(n <= 64)?;
        let data = ui.word(list, 0x18)?;
        let mut bytes = value.text.len();
        for i in 0..n {
            let row = ui.word(data, i * 8)?;
            header(ui, row, layout.answer)?;
            let index = dword(row, 0x98)?;
            let (id, active) = nodes::answer(ui, instance, index)?;
            require(
                !route.rows.contains(&row)
                    && !value
                        .answers
                        .iter()
                        .any(|a| a.index == index || a.node == id),
            )?;
            let text = body(ui, row, 0x60)?;
            bytes += text.len();
            require(bytes <= 65536)?;
            route.rows.push(row);
            value.answers.push(DialogueAnswer {
                index,
                node: id,
                enabled: active && ui.flag(row, 0x48)?,
                text,
            });
        }
        let ready = interactive && !modal && ui.flag(dc,0x7a8)? && ui.flag(dc,0x7c0)?
            && !ui.flag(dc,0x7f0)? && ui.flag(dc,0x850)?
            // ck:1050 can submit Highlight when ContinueAnswer exists.
            && ui.word(vm,0x318)?==0 && ui.word(vm,0x2c0)?==0;
        route.buttons.resize(n, 0);
        if ready {
            controls::resolve(ui, &mut route, value.show_answers)?;
        }
        for (answer, button) in value.answers.iter_mut().zip(&route.buttons) {
            answer.enabled &= value.show_answers && *button != 0;
        }
        value.can_skip = route.skip != 0 && !value.show_answers && !value.text.is_empty();
    }
    unchanged(instance, nodes::instance(ui, key)?)?;
    unchanged(node, nodes::current(ui, instance)?)?;
    Ok(Some(Snapshot { value, route }))
}

pub(super) fn dispatch(ui: &Ui, snapshot: &Snapshot, command: DialogueCommand) -> Result<()> {
    let current = sample(ui)?.ok_or(Error::Stale)?;
    if current != *snapshot {
        return Err(Error::Stale);
    }
    if let DialogueCommand::Roll(action) = command {
        require(current.value.check.as_ref().and_then(|c| c.action) == Some(action))?;
        return roll::dispatch(ui, action, current.route.roll);
    }
    let (source, entry) = if let DialogueCommand::Answer(id) = command {
        let index = current
            .value
            .answers
            .iter()
            .position(|a| a.enabled && a.node == id)
            .ok_or(Error::Unavailable)?;
        (current.route.buttons[index], ui.peer(0x2125d00, 0x2124d10))
    } else {
        require(current.value.can_skip)?;
        (current.route.skip, ui.peer(0x214ddd0, 0x214dea0))
    };
    require(source != 0)?;
    // SAFETY: the fresh route proved LSButton::OnClick or the equivalent
    // LSInputBinding::ExecuteBoundCommand. Neither receiver is reused.
    let call: unsafe extern "C" fn(usize) = unsafe { transmute(entry) };
    unsafe { call(source) };
    Ok(())
}
