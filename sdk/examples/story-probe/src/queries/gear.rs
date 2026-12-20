//! Shared story inventory calls and event decoding for the explicit equipment experiments.
use super::*;
use crate::observations::{ADD, ADDED, EQUIP, EQUIPPED};

#[derive(Clone, Debug)]
pub(crate) struct Signal {
    pub(super) id: u32,
    pub(super) item: String,
    pub(super) actor: String,
    pub(super) template: Option<String>,
}

pub(super) fn signal(id: u32, mut args: usize) -> Result<Signal> {
    let added = id == ADDED.handle();
    let signature = if added { ADDED } else { EQUIPPED };
    let mut fields = Vec::new();
    for &ty in signature.types() {
        let bytes = Local
            .read::<24>(args)
            .filter(|_| args.is_multiple_of(8))
            .ok_or("unreadable event argument")?;
        if bytes[16..18] != [ty, 0] || bytes[18] != 1 {
            return Err("event argument shape changed");
        }
        if ty != 4 {
            let node = Node {
                value: u64::from_le_bytes(bytes[8..16].try_into().unwrap()),
                ..Node::default()
            };
            fields.push(guid(&text(&node)?)?.to_owned());
        }
        args = usize::from_le_bytes(bytes[..8].try_into().unwrap());
    }
    if args != 0 {
        return Err("unexpected extra event argument");
    }
    let actor = fields.pop().ok_or("missing actor")?;
    let item = fields.pop().ok_or("missing item")?;
    Ok(Signal {
        id,
        item,
        actor,
        template: fields.pop(),
    })
}

pub(super) struct Interface<'a> {
    pub methods: &'a Methods,
    pub session: &'a Session,
    pub scope: Scope,
    pub current: &'a dyn Fn() -> Result<()>,
}

pub(super) enum Command<'a> {
    Add(&'a CStr),
    Equip(&'a CStr),
}

pub(super) fn dispatch(
    methods: &Methods,
    callback: Query,
    host: &CStr,
    action: Command<'_>,
) -> Result<()> {
    use Input::{Integer, Text};
    let mut args = Arguments::new(methods);
    match action {
        Command::Add(template) => args.invoke(
            callback,
            ADD.handle(),
            ADD.types(),
            &[Text(template), Text(host), Integer(1), Integer(0)],
        )?,
        Command::Equip(item) => args.invoke(
            callback,
            EQUIP.handle(),
            EQUIP.types(),
            &[Text(host), Text(item), Integer(1), Integer(0), Integer(0)],
        )?,
    };
    Ok(())
}

pub(super) trait Game {
    fn count(&self, template: &CStr, host: &CStr) -> Result<i32>;
    fn id(&self, op: Read, inputs: &[&CStr]) -> Result<CString>;
    fn command(&self, actor: &CStr, action: Command<'_>) -> Result<()>;
}

impl Game for Interface<'_> {
    fn count(&self, template: &CStr, host: &CStr) -> Result<i32> {
        (self.current)()?;
        let value =
            Arguments::new(self.methods).read(Read::Count, &[template, host])?[2].value as i32;
        (self.current)()?;
        Ok(value)
    }
    fn id(&self, op: Read, inputs: &[&CStr]) -> Result<CString> {
        (self.current)()?;
        let mut chain = Arguments::new(self.methods);
        let result = chain.read(op, inputs)?;
        (self.current)()?;
        text(result.last().ok_or("missing identifier")?)
    }
    fn command(&self, actor: &CStr, action: Command<'_>) -> Result<()> {
        let signature = match action {
            Command::Add(_) => ADD,
            Command::Equip(_) => EQUIP,
        };
        let callback = call(self.session, self.scope, signature)?;
        (self.current)()?;
        dispatch(self.methods, callback, actor, action)?;
        (self.current)()
    }
}
