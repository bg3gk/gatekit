use super::*;

fn host_matches(config: &Value, report: &Value, host: &CStr) -> Result<()> {
    if config["host"] != guid(host)?
        || config["region"] != report["GetRegion"]
        || report["GetHostCharacter"] != config["host"]
        || report["GetUserCount"] != 1
        || report["IsPlayer"] != 1
    {
        return Err("unexpected actor experiment host");
    }
    Ok(())
}

fn verified_row(scope: Scope, session: &Session) -> Result<()> {
    let count = Local
        .word(scope.registry, 0x2c)
        .ok_or("missing DIV registry")?;
    let rows = Local
        .pointer(scope.registry, 0x20)
        .ok_or("missing DIV rows")?;
    let ordinal = (CREATE.handle() >> 3) & 0x1ff_ffff;
    if count != 1303 || ordinal >= count {
        return Err("invalid DIV bounds");
    }
    let row = Local
        .pointer(rows, ordinal as usize * 8)
        .ok_or("missing CreateAt")?;
    let table = Local.pointer(row, 0).ok_or("missing CreateAt table")?;
    let method = Local
        .read::<8>(table.checked_add(8).ok_or("invalid table")?)
        .ok_or("missing CreateAt method")?;
    let method = usize::from_le_bytes(method);
    if Local.word(row, 0x18) != Some(CREATE.types().len() as u32)
        || Local.word(row, 0x28) != Some(CREATE.handle())
        || table.checked_sub(session.base) != Some(session.image.div_method.0)
        || method.checked_sub(session.base) != Some(session.image.div_method.1)
        || !crate::bindings::image_method(session.base, table, method)
    {
        return Err("unexpected CreateAt method or arity");
    }
    Ok(())
}

pub(super) struct View<'a> {
    pub(super) methods: &'a Methods,
    pub(super) current: &'a dyn Fn() -> Result<()>,
}
impl View<'_> {
    fn read<T>(&self, op: Read, actor: &CStr, f: impl FnOnce(&[Node]) -> Result<T>) -> Result<T> {
        (self.current)()?;
        let mut args = Arguments::new(self.methods);
        let nodes = args.read(op, &[actor])?;
        (self.current)()?;
        f(&nodes[1..])
    }
    pub(super) fn flag(&self, op: Read, actor: &CStr) -> Result<i32> {
        self.read(op, actor, |v| match v[0].value as i32 {
            n @ 0..=1 => Ok(n),
            _ => Err("invalid actor flag"),
        })
    }
    fn position(&self, actor: &CStr) -> Result<[f32; 3]> {
        self.read(Read::Position, actor, staging::position)
    }
    pub(super) fn restored(&self, host: &CStr, actor: &CStr, out: &mut Value) -> Result<()> {
        out["IsControlled"] = json!(self.flag(Read::Controlled, host)?);
        if out["IsControlled"] != 1 {
            return Err("host control unconfirmed");
        }
        out["Exists"] = json!(self.flag(Read::Exists, actor)?);
        if out["Exists"] != 0 {
            return Err("actor restoration unconfirmed");
        }
        Ok(())
    }
    fn locate(&self, host: &CStr, point: [f32; 3]) -> Result<()> {
        let p = self.position(host)?;
        check_point(p, point)?;
        (self.current)()?;
        if staging::find(self.methods, offset(p), host)? != point {
            return Err("candidate changed after staging");
        }
        (self.current)()
    }
    pub(super) fn verify(&self, t: &Trial, report: &mut Value) -> Result<()> {
        let id = t.instance.as_deref().ok_or("missing actor")?;
        let actor = CString::new(id).map_err(|_| "invalid actor id")?;
        for op in [
            Read::Exists,
            Read::Character,
            Read::Template,
            Read::OnStage,
            Read::Region,
            Read::Position,
        ] {
            report["step"] = json!(op.name());
            let checked = match op {
                Read::Template => {
                    let key = self.read(op, &actor, |v| text(&v[0]))?;
                    let template = guid(&key)?;
                    report[op.name()] = json!(template);
                    template == TEMPLATE
                }
                Read::Region => {
                    let region = self.read(op, &actor, |v| text(&v[0]))?;
                    let region = region.to_str().map_err(|_| "invalid region")?;
                    report[op.name()] = json!(region);
                    region == t.region
                }
                Read::Position => {
                    let position = self.position(&actor)?;
                    report[op.name()] = json!(position);
                    let [x, y, z] = position;
                    (x - t.point[0]).hypot(z - t.point[2]) <= RADIUS
                        && (y - t.point[1]).abs() <= RADIUS
                }
                _ => {
                    let value = self.flag(op, &actor)?;
                    report[op.name()] = json!(value);
                    value == 1
                }
            };
            if !checked {
                return Err("temporary actor verification failed");
            }
        }
        Ok(())
    }
}

impl Control {
    fn table(probe: &Probe, before: Scope, generation: u64) -> Result<()> {
        let ok = probe
            .state
            .lock()
            .map_err(|_| "invalid story state")?
            .active
            .as_ref()
            .is_some_and(|active| {
                active.current(generation, probe.owners.hash_one(before.owner))
                    && active.thread == thread()
                    && active.table.actor()
                    && {
                        #[cfg(feature = "paired-daggers")]
                        {
                            active.table.equipment()
                        }
                        #[cfg(not(feature = "paired-daggers"))]
                        {
                            true
                        }
                    }
            });
        if !ok {
            return Err("unconfirmed actor mappings");
        }
        Ok(())
    }

    pub(super) fn check(&self, probe: &Probe, owner: usize, stamp: u64) -> Result<Scope> {
        if self.retired.load(Ordering::Acquire)
            || !probe.ready.load(Ordering::Acquire)
            || probe.generation.load(Ordering::Acquire) != 1
            || !probe.slots.owned()
        {
            return Err("actor experiment expired");
        }
        let now = scope(&probe.session, owner)?;
        if probe.owners.hash_one(now) != stamp {
            return Err("different server context");
        }
        Ok(now)
    }

    pub(super) fn log(probe: &Probe, entry: Value) {
        if let Ok(mut state) = probe.state.lock() {
            probe.enqueue(&mut state, crate::EVENT, 1, json!({"actor":entry}));
        }
    }

    pub(crate) fn revoke(&self, probe: &Probe, reason: &'static str) {
        if self.retired.swap(true, Ordering::AcqRel) {
            return;
        }
        self.runnable.store(false, Ordering::Release);
        let entry = self.trial.lock().ok().and_then(|mut q| {
            let t = q.as_mut()?;
            let report =
                json!({"revoked":reason,"phase":format!("{:?}",t.phase),"instance":t.instance});
            t.phase = Phase::Retired;
            Some(report)
        });
        if let Some(report) = entry {
            Self::log(probe, report)
        }
    }

    pub(in crate::queries) fn start(
        &self,
        probe: &Probe,
        before: Scope,
        generation: u64,
        methods: &Methods,
        host: &CStr,
        report: &Value,
    ) -> Value {
        let mut out = json!({"completed":false});
        let attempt = (|| {
            Self::table(probe, before, generation)?;
            let config: Value =
                serde_json::from_slice(inventory::EXPERIMENT).map_err(|_| "missing fixture")?;
            host_matches(&config, report, host)?;
            let stamp = probe.owners.hash_one(before);
            if generation == 2 {
                let previous = self
                    .trial
                    .lock()
                    .map_err(|_| "invalid trial")?
                    .take()
                    .ok_or("missing actor trial")?;
                let id = previous
                    .instance
                    .as_deref()
                    .ok_or("missing created actor")?;
                let actor = CString::new(id).map_err(|_| "invalid UUID")?;
                out["step"] = json!("Restored");
                out["instance"] = json!(id);
                let current = || {
                    if probe.ready.load(Ordering::Acquire)
                        && probe.generation.load(Ordering::Acquire) == 2
                        && self.retired.load(Ordering::Acquire)
                        && probe.slots.owned()
                        && scope(&probe.session, before.owner)? == before
                    {
                        Ok(())
                    } else {
                        Err("stale reload")
                    }
                };
                let game = View {
                    methods,
                    current: &current,
                };
                game.restored(host, &actor, &mut out)?;
                #[cfg(feature = "paired-daggers")]
                {
                    inventory::baseline(&config, report, |_| false)?;
                    previous.daggers.restored(
                        &game,
                        &gear::Interface {
                            methods,
                            session: &probe.session,
                            scope: before,
                            current: &current,
                        },
                        host,
                        &mut out,
                    )?;
                }
            } else {
                if self.issued.swap(true, Ordering::AcqRel) {
                    return Err("actor creation already attempted");
                }
                inventory::admit(&config, true, generation, host, report)?;
                let t = Trial::arm(&config, report, stamp)?;
                verified_row(self.check(probe, before.owner, stamp)?, &probe.session)?;
                out["step"] = json!("Ready");
                out["point"] = json!(t.point);
                out["template"] = json!(TEMPLATE);
                #[cfg(feature = "paired-daggers")]
                {
                    let current = || self.check(probe, before.owner, stamp).map(drop);
                    let view = View {
                        methods,
                        current: &current,
                    };
                    let game = gear::Interface {
                        methods,
                        session: &probe.session,
                        scope: before,
                        current: &current,
                    };
                    t.daggers.hero(&view, &game, host, &mut out["control"])?;
                    out["manual"] = json!(true);
                }
                *self.trial.lock().map_err(|_| "invalid trial")? = Some(t);
                self.runnable
                    .store(!cfg!(feature = "paired-daggers"), Ordering::Release);
            }
            Ok(())
        })();
        match attempt {
            Ok(()) => out["completed"] = json!(true),
            Err(e) => {
                out["error"] = json!(e);
                self.retired.store(true, Ordering::Release)
            }
        }
        out
    }

    pub(crate) fn capture(
        &self,
        probe: &Probe,
        owner: usize,
        id: u32,
        args: usize,
    ) -> Option<Event> {
        if self.retired.load(Ordering::Acquire) || !self.issued.load(Ordering::Acquire) {
            return None;
        }
        if id == UNLOADING.handle() {
            self.revoke(probe, "level unloading");
            return None;
        }
        #[cfg(feature = "paired-daggers")]
        if pair::item_event(id) {
            return self.capture_item(probe, owner, id, args);
        }
        if id != ENTERED.handle() && id != MARKER.handle() {
            return None;
        }
        let (stamp, region) = {
            let q = self.trial.lock().ok()?;
            let t = q.as_ref()?;
            if !matches!(t.phase, Phase::Creating | Phase::Waiting) {
                return None;
            }
            (t.stamp, t.region.clone())
        };
        match self
            .check(probe, owner, stamp)
            .and_then(|_| signal(id, args, &region))
        {
            Ok(message) => message.map(Event::Spawn),
            Err(e) => {
                self.revoke(probe, e);
                None
            }
        }
    }

    pub(crate) fn observe(&self, probe: &Probe, event: Event, code: i32) {
        if code != 0 {
            self.revoke(probe, "actor event declined");
            return;
        }
        #[cfg(not(feature = "paired-daggers"))]
        let Event::Spawn(signal) = event;
        #[cfg(feature = "paired-daggers")]
        let signal = match event {
            Event::Spawn(s) => s,
            Event::Gear(s) => return self.observe_item(probe, s),
        };
        let result = {
            let Ok(mut q) = self.trial.lock() else { return };
            let Some(t) = q.as_mut() else { return };
            t.signal(&signal)
        };
        match result {
            Ok(true) => {
                Self::log(
                    probe,
                    json!({"event":if signal.entry{"EnteredLevel"}else{"EntityEvent"},"instance":signal.instance,
                    "value":if signal.entry{TEMPLATE}else{FINISHED}}),
                );
                self.runnable.store(true, Ordering::Release);
            }
            Err(e) => self.revoke(probe, e),
            _ => (),
        }
    }

    pub(crate) fn drained(&self, probe: &Probe, owner: usize) {
        #[cfg(feature = "paired-daggers")]
        let Ok(_dispatch) = self.request.dispatch.try_lock() else {
            return;
        };
        if !self.runnable.swap(false, Ordering::AcqRel) {
            return;
        }
        let t = {
            let Ok(mut q) = self.trial.lock() else { return };
            let Some(t) = q.as_mut() else { return };
            if t.begin().is_none() {
                return;
            }
            t.clone()
        };
        let mut report = json!({"phase":format!("{:?}",t.phase),"completed":false,"template":TEMPLATE,"point":t.point});
        let attempt = (|| {
            let scope = self.check(probe, owner, t.stamp)?;
            Self::table(probe, scope, 1)?;
            let methods = Methods::resolve(&probe.session)?;
            let current = || {
                #[cfg(feature = "paired-daggers")]
                self.request.current()?;
                self.check(probe, owner, t.stamp).map(drop)
            };
            let mut sample = json!({});
            let host = inspect(&methods, current, &mut sample)?;
            let config: Value =
                serde_json::from_slice(inventory::EXPERIMENT).map_err(|_| "invalid experiment")?;
            inventory::admit(&config, true, 1, &host, &sample)?;
            let game = View {
                methods: &methods,
                current: &current,
            };
            sample["IsControlled"] = json!(game.flag(Read::Controlled, &host)?);
            if guid(&host)? != t.host || sample["IsControlled"] != 1 {
                return Err("host control changed");
            }
            report["host"] = sample;
            #[cfg(feature = "paired-daggers")]
            let equipment = gear::Interface {
                methods: &methods,
                session: &probe.session,
                scope,
                current: &current,
            };
            #[cfg(feature = "paired-daggers")]
            {
                if t.phase == Phase::Creating {
                    inventory::sample(true, 1, &methods, current, &host, &mut report["host"]);
                    inventory::baseline(&config, &report["host"], |_| false)?;
                }
                t.daggers
                    .hero(&game, &equipment, &host, &mut report["control"])?;
            }
            match t.phase {
                Phase::Creating => {
                    report["step"] = json!("CreateAt");
                    game.locate(&host, t.point)?;
                    verified_row(scope, &probe.session)?;
                    current()?;
                    let id = create(&methods, t.point)?;
                    report["instance"] = json!(id);
                    let mut q = self.trial.lock().map_err(|_| "invalid trial")?;
                    q.as_mut().ok_or("missing trial")?.created(&id)?;
                    drop(q);
                    current()?;
                    self.runnable.store(true, Ordering::Release);
                }
                Phase::Verifying => {
                    report["instance"] = json!(t.instance);
                    game.verify(&t, &mut report)?;
                    current()?;
                    let mut q = self.trial.lock().map_err(|_| "invalid trial")?;
                    let trial = q
                        .as_mut()
                        .filter(|t| t.phase == Phase::Verifying)
                        .ok_or("missing trial")?;
                    #[cfg(not(feature = "paired-daggers"))]
                    {
                        trial.phase = Phase::Complete;
                        self.retired.store(true, Ordering::Release);
                    }
                    #[cfg(feature = "paired-daggers")]
                    {
                        trial.phase = Phase::Gear(pair::Step::Give);
                        self.runnable.store(true, Ordering::Release);
                    }
                }
                #[cfg(feature = "paired-daggers")]
                Phase::Gear(step) => self.advance(&t, step, &game, &equipment, &mut report)?,
                _ => return Err("unexpected trial phase"),
            }
            Ok(())
        })();
        match attempt {
            Ok(()) => report["completed"] = json!(true),
            Err(e) => {
                report["error"] = json!(e);
                self.retired.store(true, Ordering::Release)
            }
        }
        Self::log(probe, report)
    }
}
