use super::*;

// Fail closed on an unrecognized overlapping page. ActiveRoll can appear
// before Dialogue closes. Its tutorial is a separate input barrier.
pub(super) fn foreground(ui: &Ui) -> Result<Option<Foreground>> {
    let mut tutorial = None;
    let mut blocked = false;
    let mut dialogue_ready = true;
    let mut dialogue = None;
    let mut roll = None;
    let mut modal = false;
    let mut interactive = true;
    // SAFETY: only use the current locked root and direct visual children.
    unsafe {
        let focus: unsafe extern "C" fn(usize) -> u8 = transmute(ui.peer(0x45f6240, 0x45dbe20));
        for child in ui.children(ui.root())? {
            let Some(fe) = ui.framework(child)? else {
                continue;
            };
            if !ui.visible(fe) {
                continue;
            }
            let name = ui.name(fe)?;
            match name.as_str() {
                "Dialogue" => require(dialogue.replace(fe).is_none())?,
                "ActiveRoll" => require(roll.replace(fe).is_none())?,
                "ModalTutorial" => {
                    modal = true;
                    require(tutorial.replace(fe).is_none())?;
                }
                other if super::super::ui::hud(other) => {}
                _ => interactive = false,
            }
            if ui.class_name(fe)? != "ls.UIWidget" {
                interactive = false;
                continue;
            }
            if name != "Dialogue"
                && name != "ActiveRoll"
                && ui.flag(ui.prop(fe, ui.peer(0x62274a0, 0x5f9e210), 1)?, 0)?
            {
                modal = true;
                blocked |= name != "ModalTutorial";
            }
            if name == "Dialogue" {
                dialogue_ready = ui.enabled(fe)
                    && focus(fe) == 0
                    && !ui.flag(ui.prop(fe, ui.peer(0x62274a8, 0x5f9e218), 1)?, 0)?;
            }
        }
    }
    Ok(roll.or(dialogue).map(|page| Foreground {
        page,
        roll: roll.is_some(),
        modal,
        interactive: interactive && !blocked && (roll.is_some() || dialogue_ready),
        tutorial,
    }))
}

fn command(ui: &Ui, dc: usize, show: bool) -> Result<usize> {
    let cmd = ui
        .word(dc, if show { 0x8d8 } else { 0x8c8 })?
        .checked_add(16)
        .ok_or(Error::Unavailable)?;
    let table = ui.word(cmd, 0)?;
    require(
        table == ui.peer(0x56d3918, 0x56becd8)
            && ui.word(table, 0x38)? == ui.peer(0x211a6a0, 0x2119780)
            && ui.word(table, 0x40)? == ui.peer(0x211a6f0, 0x21197d0)
            && ui.word(cmd, 0x28)? == dc + 0x40
            && ui.word(cmd, 0x58)? == dc
            && ui.word(cmd, 0x60)?
                == if show {
                    ui.peer(0x1742fa0, 0x1741f30)
                } else {
                    ui.peer(0x17431e0, 0x1742170)
                },
    )?;
    Ok(cmd)
}

pub(super) fn button(ui: &Ui, fe: usize, cmd: usize, param: usize) -> Result<bool> {
    let t = ui.peer(0x56d6208, 0x56c16e0);
    let source = fe + 0x278;
    let vt = ui.peer(0x56d66b8, 0x56c15f0);
    require(
        ui.word(fe, 0)? == t
            && ui.word(t, 0x478)? == ui.peer(0x2125d00, 0x2124d10)
            && ui.word(source, 0)? == vt,
    )?;
    let get = |slot, entry| -> Result<usize> {
        require(ui.word(vt, slot)? == entry)?;
        // SAFETY: the verified LSButton's live ICommandSource getter.
        let f: unsafe extern "C" fn(usize) -> usize = unsafe { transmute(entry) };
        Ok(unsafe { f(source) })
    };
    Ok(get(0x30, ui.peer(0x469aca0, 0x4680880))? == cmd
        && get(0x38, ui.peer(0x469ad60, 0x4680940))? == param
        && get(0x40, ui.peer(0x469add0, 0x46809b0))? == 0)
}

pub(super) fn resolve(ui: &Ui, r: &mut Route, show: bool) -> Result<()> {
    let cmd = command(ui, r.dc, show)?;
    let mut stack = vec![(r.page, false)];
    let mut budget = 4096usize;
    let mut bindings = Vec::new();
    let mut panel = None;
    let mut area = None;
    let mut list = None;
    // SAFETY: all visuals remain in this callback. The command and parameter
    // are validated against the page receiver and exact row or player ID.
    unsafe {
        let can: unsafe extern "C" fn(usize, usize) -> u8 =
            transmute(ui.peer(0x211a6a0, 0x2119780));
        while let Some((node, mut inside)) = stack.pop() {
            budget = budget.checked_sub(1).ok_or(Error::Capacity)?;
            if let Some(fe) = ui.framework(node)? {
                let visible = ui.visible(fe) && ui.enabled(fe);
                match ui.name(fe)?.as_str() {
                    "DialogueContainer" => require(
                        panel
                            .replace(visible && ui.data_context(fe)? == r.vm)
                            .is_none(),
                    )?,
                    "AnswersContainer" => require(
                        area.replace((
                            ui.visible(fe),
                            ui.enabled(fe) && ui.data_context(fe)? == r.vm,
                        ))
                        .is_none(),
                    )?,
                    "answerList" => {
                        inside = visible && ui.data_context(fe)? == r.vm;
                        require(list.replace(inside).is_none())?
                    }
                    _ => {}
                }
                let vt = ui.word(fe, 0)?;
                if !show
                    && vt == ui.peer(0x56deb30, 0x56c9fb0)
                    && ui.word(fe, 0x270)? == ui.peer(0x56def50, 0x56c9ee0)
                {
                    let get: unsafe extern "C" fn(usize) -> usize =
                        transmute(ui.peer(0x214db20, 0x214dbf0));
                    if get(fe) == cmd {
                        let p = ui.word(ui.prop(fe, ui.peer(0x62279d8, 0x5f9e6c0), 8)?, 0)?;
                        let valid = ui.enabled(fe)
                            && ui.data_context(fe)? == r.dc
                            && copy::<2>(p, 16)? == copy(r.dc, 0x1c8)?
                            && can(cmd, p) == 1;
                        bindings.push((fe, ui.word(p, 0)?, valid));
                    }
                }
                if show && inside && visible && vt == ui.peer(0x56d6208, 0x56c16e0) {
                    let param = ui.data_context(fe)?;
                    if let Some(i) = r.rows.iter().position(|x| *x == param)
                        && button(ui, fe, cmd, param)?
                        && can(cmd, param) == 1
                    {
                        require(r.buttons[i] == 0)?;
                        r.buttons[i] = fe;
                    }
                }
            }
            let children = ui.children(node)?;
            if stack.len() + children.len() > budget {
                return Err(Error::Capacity);
            }
            stack.extend(children.into_iter().map(|child| (child, inside)));
        }
    }
    if show && (list != Some(true) || area != Some((true, true))) {
        r.buttons.fill(0);
    }
    // Dialogue.xaml binds UISkipDialog and UISelectSlot1 to this same
    // command. Execute exactly one equivalent binding with its own parameter.
    if !show
        && panel == Some(true)
        && area == Some((false, true))
        && let [(a, t, true), (b, u, true)] = bindings.as_slice()
        && a != b
        && t == u
    {
        r.skip = *a;
    }
    Ok(())
}
