//! Steam 27290467 keyboard ActiveRoll. Preserve the source control's own
//! parameter and event path. No synthetic clicks, key events or rerolls.
use super::*;

#[derive(Clone, Copy, Default, PartialEq)]
pub(super) struct Binding {
    source: usize,
    command: usize,
    param: usize,
    page: usize,
}

fn command(ui: &Ui, dc: usize, cmd: usize, handler: usize) -> Result<()> {
    let t = ui.peer(0x56d3918, 0x56becd8);
    require(
        ui.word(cmd, 0)? == t
            && ui.word(t, 0x38)? == ui.peer(0x211a6a0, 0x2119780)
            && ui.word(t, 0x40)? == ui.peer(0x211a6f0, 0x21197d0)
            && ui.word(cmd, 0x28)? == dc + 0x40
            && ui.word(cmd, 0x58)? == dc
            && ui.word(cmd, 0x60)? == handler,
    )
}

fn object(ui: &Ui, fe: usize, v: u32, d: u32) -> Result<usize> {
    // SAFETY: caller has identified the live dependency object and property.
    ui.word(unsafe { ui.prop(fe, ui.peer(v, d), 8)? }, 0)
}

fn input(ui: &Ui, fe: usize) -> Result<usize> {
    require(
        ui.word(fe, 0)? == ui.peer(0x56deb30, 0x56c9fb0)
            && ui.word(fe, 0x270)? == ui.peer(0x56def50, 0x56c9ee0),
    )?;
    // SAFETY: the same LSInputBinding command getter used for dialogue.
    let get: unsafe extern "C" fn(usize) -> usize =
        unsafe { transmute(ui.peer(0x214db20, 0x214dbf0)) };
    Ok(unsafe { get(fe) })
}

// Inspect the existing trigger collection. The normal Triggers getter can
// allocate one and would modify the tree while taking a snapshot.
fn trigger(ui: &Ui, fe: usize, cmd: usize, start: bool) -> Result<(usize, usize)> {
    let collection = object(ui, fe, 0x6204178, 0x5f7ae68)?;
    require(ui.word(collection, 0)? == ui.peer(0x536d080, 0x53582e0))?;
    let n = dword(collection, 0xf0)? as usize;
    require(n <= 32)?;
    let mut found = None;
    for i in 0..n {
        let event = ui.word(ui.word(collection, 0xe8)?, i * 8)?;
        if ui.word(event, 0)? != ui.peer(0x53bc608, 0x53a7868) {
            continue;
        }
        // SAFETY: EventTrigger.EventName stores a Noesis string.
        let name = body(
            ui,
            unsafe { ui.prop(event, ui.peer(0x6207cd8, 0x5f7e9c8), 32)? },
            0,
        )?;
        if name
            != if start {
                "MouseLeftButtonDown"
            } else {
                "Click"
            }
        {
            continue;
        }
        let list = object(ui, event, 0x62054a8, 0x5f7c198)?;
        require(dword(list, 0xf0)? == if start { 1 } else { 3 })?;
        let items = ui.word(list, 0xe8)?;
        let action = ui.word(items, 0)?;
        let table = ui.peer(0x53c1d60, 0x53acfc0);
        require(
            ui.word(action, 0)? == table
                && ui.word(table, 0xc0)? == ui.peer(0x48b0a30, 0x4896610)
                && object(ui, action, 0x6207ec8, 0x5f7ebb8)?.checked_add(16) == Some(cmd),
        )?;
        // SAFETY: the InvokeCommandAction and its visual are live under the predicate.
        unsafe {
            require(
                ui.flag(ui.prop(action, ui.peer(0x6204778, 0x5f7b468), 1)?, 0)?
                    && ui.flag(ui.prop(fe, ui.peer(0x62034f8, 0x5f7a1e8), 1)?, 0)?,
            )?;
        }
        let param = object(ui, action, 0x6207ed0, 0x5f7ebc0)?;
        if start {
            require(
                ui.word(param, 0)? == ui.peer(0x55970a8, 0x55824d8)
                    && body(ui, param, 16)? == "True",
            )?;
        } else {
            require(
                param == 0
                    && ui.word(ui.word(items, 8)?, 0)? != table
                    && ui.word(ui.word(items, 16)?, 0)? != table,
            )?;
        }
        require(found.replace((event, param)).is_none())?;
    }
    found.ok_or(Error::Unavailable)
}

fn resolve(ui: &Ui, r: &Route, action: RollAction, success: bool, page: usize) -> Result<Binding> {
    use RollAction::*;
    let mut source = None;
    let mut binding = None;
    let mut stack = vec![(page, false)];
    let mut budget = 4096usize;
    // SAFETY: bounded walk of the current page, borrowed under the UI lock.
    unsafe {
        require(ui.enabled(page))?;
        let dc = ui.data_context(page)?;
        require(copy::<2>(dc, 0x1c8)? == copy(r.dc, 0x1c8)?)?;
        while let Some((node, mut holder)) = stack.pop() {
            budget = budget.checked_sub(1).ok_or(Error::Capacity)?;
            if let Some(fe) = ui.framework(node)? {
                let name = ui.name(fe)?;
                let chosen = match action {
                    Tutorial => {
                        if ui.word(fe, 0)? == ui.peer(0x56deb30, 0x56c9fb0) {
                            let cmd = input(ui, fe)?;
                            require(binding.replace(cmd).is_none())?;
                        }
                        name == "TutorialFinishButton"
                    }
                    Start => {
                        if name == "DieControlHolder" {
                            holder = ui.visible(fe) && ui.enabled(fe) && ui.data_context(fe)? == dc;
                        }
                        holder && name == "DieHolder" && ui.class_name(fe)? == "Grid"
                    }
                    Accelerate => name == "UserTrigger",
                    Continue => {
                        name == if success {
                            "SuccessButtons"
                        } else {
                            "ContinueBtn"
                        }
                    }
                };
                if chosen {
                    require(
                        ui.enabled(fe)
                            && (action == Accelerate || ui.visible(fe))
                            && (action == Tutorial || ui.data_context(fe)? == dc)
                            && source.replace(fe).is_none(),
                    )?;
                }
            }
            let children = ui.children(node)?;
            if stack.len() + children.len() > budget {
                return Err(Error::Capacity);
            }
            stack.extend(children.into_iter().map(|c| (c, holder)));
        }
        let mut source = source.ok_or(Error::Unavailable)?;
        let (cmd, handler) = match action {
            Tutorial => {
                // The last-step button and the page binding must agree.
                // The same button can be rebound to NextStep.
                let cmd = binding.ok_or(Error::Unavailable)?;
                require(
                    ui.word(dc, 0)? == ui.peer(0x5601648, 0x55eca68)
                        && controls::button(ui, source, cmd, 0)?,
                )?;
                (cmd, ui.peer(0x1758960, 0x17578f0))
            }
            Continue => (
                ui.word(dc, 0xa20)?
                    .checked_add(16)
                    .ok_or(Error::Unavailable)?,
                ui.peer(0x1548bc0, 0x1547b70),
            ),
            _ => (
                ui.word(dc, 0x9c0)?
                    .checked_add(16)
                    .ok_or(Error::Unavailable)?,
                ui.peer(0x1548690, 0x1547640),
            ),
        };
        command(ui, dc, cmd, handler)?;
        let param = match action {
            Tutorial => 0,
            Start => {
                let (event, param) = trigger(ui, source, cmd, true)?;
                source = event;
                param
            }
            Continue => {
                require(controls::button(ui, source, 0, 0)?)?;
                trigger(ui, source, cmd, false)?.1
            }
            Accelerate => {
                require(input(ui, source)? == cmd)?;
                let p = object(ui, source, 0x62279d8, 0x5f9e6c0)?;
                require(ui.word(p, 0)? == ui.peer(0x5574888, 0x555fc70) && ui.flag(p, 16)?)?;
                p
            }
        };
        let can: unsafe extern "C" fn(usize, usize) -> u8 =
            transmute(ui.peer(0x211a6a0, 0x2119780));
        require(can(cmd, param) == 1)?;
        Ok(Binding {
            source,
            command: cmd,
            param,
            page,
        })
    }
}

pub(super) fn read(
    ui: &Ui,
    r: &Route,
    props: usize,
    modal: bool,
    interactive: bool,
    tutorial: Option<usize>,
) -> Result<(ActiveRoll, Binding)> {
    let dc = r.dc;
    let phase = u8::try_from(dword(dc, 0x7a8)?).map_err(|_| Error::Unavailable)?;
    require(phase <= 5)?;
    let (skill, ability, difficulty) = labels::read(ui, r.page, dc)?;
    let skipped = ui.flag(dc, 0x8f8)?;
    let flags = ui.byte(dc, 0xd10)?;
    let success = ui.flag(dc, 0x8e0)?;
    let result = if phase == 5 {
        // ck:661 identifies a byte. The supported observations do not
        // establish signedness for high-bit values.
        let total = ui.byte(dc, 0x868)?;
        require(total <= i8::MAX as u8)?;
        Some(RollResult {
            total: i32::from(total),
            success,
        })
    } else {
        None
    };
    let candidate = if !interactive {
        None
    } else if modal {
        tutorial
            .filter(|_| phase == 1)
            .map(|p| (RollAction::Tutorial, p))
    } else if !ui.flag(dc, 0x928)? {
        None
    } else {
        match phase {
            1 if flags & 1 == 0 && !skipped => Some((RollAction::Start, r.page)),
            3 if !skipped => Some((RollAction::Accelerate, r.page)),
            5 if flags & 16 == 0 && ui.byte(props, 0x9d0)? == 0 => {
                Some((RollAction::Continue, r.page))
            }
            _ => None,
        }
    };
    let mut binding = Binding::default();
    let action = candidate.and_then(|(action, page)| {
        binding = resolve(ui, r, action, success, page).ok()?;
        Some(action)
    });
    Ok((
        ActiveRoll {
            phase,
            difficulty,
            skill,
            ability,
            skipped,
            result,
            action,
        },
        binding,
    ))
}

pub(super) fn dispatch(ui: &Ui, action: RollAction, b: Binding) -> Result<()> {
    require(b.source != 0)?;
    // SAFETY: fresh resolve in this same locked callback checked trigger,
    // binding or button, its receiver, its parameter and CanExecute.
    unsafe {
        if action == RollAction::Start {
            let invoke: unsafe extern "C" fn(usize, usize) =
                transmute(ui.peer(0x47047b0, 0x46ea390));
            invoke(b.source, 0);
        } else {
            let entry = if action == RollAction::Accelerate {
                ui.peer(0x214ddd0, 0x214dea0)
            } else {
                ui.peer(0x2125d00, 0x2124d10)
            };
            let call: unsafe extern "C" fn(usize) = transmute(entry);
            call(b.source);
        }
    }
    Ok(())
}
