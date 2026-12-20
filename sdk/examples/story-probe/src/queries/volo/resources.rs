//! Inspect the two fixed resources independently of the actors' dialog assignments.
use super::*;
use crate::{
    dialogs::{ORDINARY, SURGERY},
    observations::{Signature, interaction::*},
};

pub(in crate::queries) fn sample(
    methods: &Methods,
    hero: &CStr,
    verify: impl Fn(Signature) -> Result<()>,
) -> Result<Value> {
    let query = |op: Signature, inputs: &[Input<'_>]| {
        verify(op)?;
        let mut args = Arguments::new(methods);
        let values = match args.invoke(methods.query, op.handle(), op.types(), inputs) {
            // In particular, stock story rules test for an absent non-automated
            // dialog by negating SpeakerGetDialog. Never read declined outputs.
            Err(DECLINED) => return Ok(json!("declined")),
            other => other?,
        };
        let out = &values[inputs.len()..];
        match out {
            [flag] if flag.tag == 1 && matches!(flag.value as i32, 0 | 1) => {
                Ok(json!(flag.value as i32))
            }
            [id] if id.tag == 11 => Ok(json!(guid(&text(id)?)?)),
            [id, instance] if id.tag == 11 && instance.tag == 1 => {
                Ok(json!({"dialog":guid(&text(id)?)?,"instance":instance.value as i32}))
            }
            _ => Err("unexpected dialog query result"),
        }
    };
    use Input::{Integer, Text};
    let mut out = json!({});
    let speaker = CString::new(VOLO).map_err(|_| "invalid speaker")?;
    for (key, actor) in [("hero", hero), ("speaker", speaker.as_c_str())] {
        let has = query(HAS_DEFAULT, &[Text(actor)])?;
        if has == 1 {
            out[key][DEFAULT.name()] = query(DEFAULT, &[Text(actor)])?;
        }
        out[key][HAS_DEFAULT.name()] = has;
        out[key][ACTIVE.name()] = query(ACTIVE, &[Text(actor), Integer(0)])?;
    }
    for (key, resource) in [("ordinary", ORDINARY), ("operation", SURGERY)] {
        let id = CString::new(resource).map_err(|_| "invalid dialog resource")?;
        let automated = query(AUTOMATED, &[Text(&id)])?;
        if automated != "declined" {
            // __GLOBAL_Dialogs uses slots 1 and 2 for graph indices 0 and 1.
            for slot in [1, 2] {
                out[key][LINES.name()][slot.to_string()] =
                    query(LINES, &[Text(&id), Integer(slot)])?;
            }
        }
        out[key][AUTOMATED.name()] = automated;
        out[key]["resource"] = json!(resource);
    }
    Ok(out)
}
