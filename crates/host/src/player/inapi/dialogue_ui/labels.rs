//! Localized labels on the keyboard ActiveRoll page. Never use their text
//! to select a check or infer the result.
use super::*;

pub(super) fn read(ui: &Ui, page: usize, dc: usize) -> Result<(String, String, u8)> {
    let mut header = None;
    let mut target = None;
    let mut stack = vec![page];
    let mut budget = 4096usize;
    // SAFETY: all visuals come from the current ActiveRoll under its UI lock.
    unsafe {
        while let Some(node) = stack.pop() {
            budget = budget.checked_sub(1).ok_or(Error::Capacity)?;
            if let Some(fe) = ui.framework(node)? {
                match ui.name(fe)?.as_str() {
                    "headerSection" => require(header.replace(fe).is_none())?,
                    "textBlockTargetNumber" => require(target.replace(fe).is_none())?,
                    _ => {}
                }
            }
            let children = ui.children(node)?;
            if stack.len() + children.len() > budget {
                return Err(Error::Capacity);
            }
            stack.extend(children);
        }

        // ActiveRoll.xaml headerSection contains the selected line, a
        // separator, SkillOrAbility and AbilityCheckText, in that order.
        let panel = header.ok_or(Error::Unavailable)?;
        require(ui.class_name(panel)? == "StackPanel" && ui.data_context(panel)? == dc)?;
        let children = ui.children(panel)?;
        let &[line, separator, skill, ability] = children.as_slice() else {
            return Err(Error::Unavailable);
        };
        require(ui.class_name(line)? == "TextBlock" && ui.class_name(separator)? == "Image")?;
        let skill = ui.label(skill, dc)?;
        require(!skill.is_empty())?;
        let ability = ui.label(ability, dc)?;
        // DiceAnimation.xaml binds this label to Roll.DifficultyCheck.
        // The neighboring TargetNumber property can have a different value.
        let label = ui.label(target.ok_or(Error::Unavailable)?, dc)?;
        require(label.bytes().all(|b| b.is_ascii_digit()))?;
        let difficulty = label.parse::<u8>().map_err(|_| Error::Unavailable)?;
        Ok((skill, ability, difficulty))
    }
}
