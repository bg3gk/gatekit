use super::*;
use crate::player::start;
use std::{fs, path::PathBuf};

pub(super) struct Staging {
    root: PathBuf,
    files: Vec<String>,
}

impl Staging {
    pub(super) fn stage(home: &Profile, pkg: &packages::Package) -> io::Result<Self> {
        let root = home.0.join("Reload").join(&pkg.manifest.id);
        fs::create_dir_all(&root)?;
        let files = vec![
            "manifest.toml".to_owned(),
            pkg.manifest.entry.clone().unwrap(),
        ];
        for name in &files {
            fs::copy(pkg.root.join(name), root.join(name))?;
        }
        Ok(Self { root, files })
    }

    pub(super) fn write(&self, path: &str, bytes: impl AsRef<[u8]>) -> io::Result<()> {
        fs::write(self.root.join(path), bytes)
    }
}

impl Drop for Staging {
    fn drop(&mut self) {
        for name in &self.files {
            fs::remove_file(self.root.join(name)).unwrap();
        }
        let publisher = self.root.parent().unwrap();
        fs::remove_dir(&self.root).unwrap();
        if publisher.read_dir().unwrap().next().is_some() {
            return;
        }
        fs::remove_dir(publisher).unwrap();
        let base = publisher.parent().unwrap();
        if base.read_dir().unwrap().next().is_none() {
            fs::remove_dir(base).unwrap();
        }
    }
}

fn counter(home: &Profile, services: &Arc<Services>) -> io::Result<(&'static Context, Staging)> {
    let root = std::env::var_os("GATEKIT_ISOLATION_PACKAGE").unwrap();
    let pkg = packages::verify(Path::new(&root))?;
    let ctx = open_context(&pkg, &home.0, services.clone(), FULL)?;
    start(&pkg, ctx)?;
    Ok((ctx, Staging::stage(home, &pkg)?))
}

fn next(ctx: &Context) -> u32 {
    let key = ctx
        .release
        .manifest
        .contracts
        .imports
        .iter()
        .find(|item| item.operation == "example/counter/next")
        .unwrap()
        .contract();
    let bytes = ctx
        .guest
        .lock()
        .unwrap()
        .as_mut()
        .unwrap()
        .apply(&key, &u64::MAX.to_le_bytes(), 12)
        .unwrap()
        .unwrap();
    assert_eq!(&bytes[..8], &u64::MAX.to_le_bytes());
    u32::from_le_bytes(bytes[8..].try_into().unwrap())
}

/// Build the SDK reputation example with the default features, bad-schema
/// and replacement into three package trees under GATEKIT_PROVIDER_VARIANTS.
#[test]
#[ignore = "requires compiled base, bad-schema and replacement Wasm provider packages"]
fn provider_replacement_checks_the_whole_schema_before_swapping() -> io::Result<()> {
    let root = PathBuf::from(std::env::var_os("GATEKIT_PROVIDER_VARIANTS").unwrap());
    let home = Profile::new();
    let pkg = packages::verify(&root.join("base"))?;
    let ctx = open_context(&pkg, &home.0, Arc::new(Services::fixture()), FULL)?;
    start(&pkg, ctx)?;
    let run = Session::new(vec![ctx], FULL);
    let original = ctx.revision();
    let staged = Staging::stage(&home, &pkg)?;
    let entry = pkg.manifest.entry.as_deref().unwrap();
    let candidate = |variant: &str| {
        staged.write(entry, fs::read(root.join(variant).join(entry))?)?;
        run.stage(&home.0, Some(&ctx.id))
    };
    let error = run.reload(candidate("bad-schema")?).unwrap_err();
    assert!(
        error.to_string().contains("Provider schema changed"),
        "{error}"
    );
    let next = candidate("replacement")?;
    let busy = ctx.guest.lock().unwrap();
    assert!(run.reload(next).is_err());
    drop(busy);
    let stale = candidate("replacement")?;
    run.enter(1, Role::Host, Some(CAMPAIGN), Sections::new())?;
    assert!(run.reload(stale).is_err());
    let nested = candidate("replacement")?;
    run.transition(0, |_| {
        assert!(run.reload(nested).is_err());
        Ok(())
    })?;
    assert_eq!(ctx.generation(), 1);
    assert_eq!(ctx.revision(), original);
    let second = candidate("replacement")?;
    run.reload(candidate("replacement")?)?;
    assert_eq!(ctx.generation(), 2);
    assert_ne!(ctx.revision(), original);
    assert!(run.reload(second).is_err());
    run.reload(candidate("base")?)?;
    assert_eq!(ctx.generation(), 3);
    assert_eq!(ctx.revision(), original);
    run.shutdown();
    Ok(())
}

#[test]
#[ignore = "requires GATEKIT_ISOLATION_PACKAGE containing the compiled counter"]
fn verified_snapshot_commits_on_event_thread_and_failed_preparation_preserves_state()
-> io::Result<()> {
    let home = Profile::new();
    let services = Arc::new(Services::fixture());
    let (ctx, staged) = counter(&home, &services)?;
    let run = Session::new(vec![ctx], FULL);
    let original = ctx.revision();
    let target = Some(ctx.id.as_str());
    assert!(run.stage(&home.0, Some("../example/dialogue-bow")).is_err());
    assert!(run.stage(&home.0, Some("gatekit/unknown")).is_err());
    let entry = ctx.release.manifest.entry.as_deref().unwrap();
    let bytes = fs::read(staged.root.join(entry))?;
    assert_eq!(next(ctx), 1);
    let candidate = run.stage(&home.0, target)?;
    let busy = ctx.guest.lock().unwrap();
    assert!(run.reload(candidate).is_err());
    drop(busy);
    assert_eq!(ctx.generation(), 1);
    assert_eq!(ctx.revision(), original);
    assert_eq!(next(ctx), 2);
    let manifest = fs::read_to_string(staged.root.join("manifest.toml"))?;
    staged.write("manifest.toml", manifest.replace("1.0.0", "1.1.0"))?;
    let accepted = packages::verify(&staged.root)?;
    let menu = run.stage(&home.0, None)?;
    let wrong_thread = run.stage(&home.0, None)?;
    thread::scope(|scope| {
        assert!(
            scope
                .spawn(|| run.reload(wrong_thread))
                .join()
                .unwrap()
                .is_err()
        )
    });
    let reader = services.code.read().unwrap();
    assert!(run.reload(run.stage(&home.0, None)?).is_err());
    drop(reader);
    run.enter(1, Role::Host, Some(CAMPAIGN), Sections::new())?;
    assert!(run.reload(menu).is_err());
    let before_leave = run.stage(&home.0, None)?;
    run.leave(1)?;
    assert!(run.reload(before_leave).is_err());
    run.enter(2, Role::Host, Some(CAMPAIGN), Sections::new())?;
    run.prepare_save(2, 7)?;
    assert!(run.reload(run.stage(&home.0, None)?).is_err());
    run.finish_save(2, 7, false)?;
    let pending = thread::scope(|scope| scope.spawn(|| run.stage(&home.0, None)).join().unwrap())?;
    let stale = run.stage(&home.0, None)?;
    assert_eq!(ctx.generation(), 1);
    // Contents can change after verification. The SDL thread never reopens them.
    staged.write(entry, b"unverified")?;
    assert_eq!(next(ctx), 3);
    assert_eq!(run.reload(pending)?, 1);
    assert_eq!(ctx.revision(), (&accepted).into());
    assert_eq!(ctx.generation(), 2);
    // Instance globals belong to the replaced generation.
    assert_eq!(next(ctx), 1);
    assert!(run.reload(stale).is_err());
    assert!(run.stage(&home.0, target).is_err());
    assert_eq!(ctx.generation(), 2);
    assert_eq!(next(ctx), 2);
    staged.write(entry, bytes)?;
    let changed = manifest.replace("Isolated counter", "Changed counter");
    assert_ne!(changed, manifest);
    staged.write("manifest.toml", changed)?;
    assert!(run.stage(&home.0, None).is_err());
    staged.write("manifest.toml", manifest)?;
    staged.write("new-resource.txt", "changed")?;
    assert!(run.stage(&home.0, None).is_err());
    fs::remove_file(staged.root.join("new-resource.txt"))?;
    assert_eq!(run.reload(run.stage(&home.0, None)?)?, 2);
    assert_eq!(next(ctx), 1);
    assert_eq!(ctx.generation(), 3);
    run.shutdown();
    assert!(run.stage(&home.0, target).is_err());
    Ok(())
}

#[test]
#[ignore = "requires GATEKIT_ISOLATION_PACKAGE and GATEKIT_WASM_PACKAGE"]
fn two_guests_publish_together_or_leave_the_previous_generation_running() -> io::Result<()> {
    let home = Profile::new();
    let services = Arc::new(Services::fixture());
    let (ctx, _counter_files) = counter(&home, &services)?;
    let root = std::env::var_os("GATEKIT_WASM_PACKAGE").expect("Set GATEKIT_WASM_PACKAGE");
    let pkg = packages::verify(Path::new(&root))?;
    let guest = open_context(&pkg, &home.0, services.clone(), 0)?;
    start(&pkg, guest)?;
    let wasm_files = Staging::stage(&home, &pkg)?;
    let run = Session::new(vec![guest, ctx], 0);
    let entry = pkg.manifest.entry.as_deref().unwrap();
    let bytes = fs::read(wasm_files.root.join(entry))?;
    let op = pkg.manifest.contracts.imports[0].contract();
    let invoke = |size| {
        guest
            .guest
            .lock()
            .unwrap()
            .as_mut()
            .unwrap()
            .apply(&op, &0u32.to_le_bytes(), size)
    };
    assert!(invoke(size_of::<u64>())?.is_some());
    assert_eq!(next(ctx), 1);
    let pending = run.stage(&home.0, None)?;
    let busy = ctx.guest.lock().unwrap();
    assert!(run.reload(pending).is_err());
    drop(busy);
    assert!(invoke(size_of::<u64>())?.is_some());
    assert_eq!((guest.generation(), ctx.generation()), (1, 1));
    wasm_files.write(entry, &bytes[..8])?;
    assert!(run.stage(&home.0, None).is_err());
    let mut changed = bytes.clone();
    let signature = format!("gatekit:{}@1", op.operation);
    let cursor = changed
        .windows(signature.len())
        .position(|w| w == signature.as_bytes())
        .unwrap();
    changed[cursor + signature.len() - 1] = b'2';
    wasm_files.write(entry, changed)?;
    assert!(run.stage(&home.0, None).is_err());
    assert_eq!(next(ctx), 2);
    assert_eq!(services.revision.load(Ordering::Acquire), 0);
    assert!(invoke(1).is_err());
    assert!(invoke(size_of::<u64>())?.is_none());
    wasm_files.write(entry, bytes)?;
    assert_eq!(run.reload(run.stage(&home.0, None)?)?, 1);
    assert_eq!((guest.generation(), ctx.generation()), (2, 2));
    assert!(invoke(size_of::<u64>())?.is_some());
    assert_eq!(next(ctx), 1);
    run.shutdown();
    Ok(())
}
