use super::*;

fn mark(qpc: u64, sequence: u64) -> Value {
    json!({"sequence":sequence,"world":1,"qpc_100ns":qpc,"event":"mark","details":{"label":"players"}})
}

#[test]
fn reject_another_profile_reload_and_out_of_order_or_incomplete_windows() -> Result<()> {
    let start = mark(7, 8);
    let identity = json!({"renderer":"dx11","pid":8,"session":"a".repeat(32),"profile":"test","build":27290467,
        "image":"96c77045bd06acf4821a0e3c7a44938b51adba19b41d696289693878177c2791","created":134420580367572454u64});
    let before =
        json!({"result":{"identity":identity,"world":1,"sequence":8,"dropped":0,"events":[start]}});
    let report = json!({"armed":context(&before)?.armed,"samples":2,"atomic":false,"replay_sha256":"proof","mapping":1,
        "client":{"scope":"local player registrations","action_permission":false,"begin_qpc_100ns":8,"end_qpc_100ns":10}});
    let after = json!({"identity":identity,"world":1,"sequence":10,"dropped":0,
        "events":[start,{"sequence":9,"world":1,"event":"UIObservation"},mark(12,10)]});
    validate(&before, "proof", &report, &after)?;
    assert!(validate(&before, "different", &report, &after).is_err());
    for (path, v) in [
        ("/world", json!(2)),
        ("/identity/created", json!(123)),
        ("/identity/profile", json!("other")),
        ("/events/0/sequence", json!(6)),
        ("/events/1/world", json!(2)),
        ("/events/1/event", json!("world")),
        ("/events/2/qpc_100ns", json!(10)),
        ("/events/2/details/label", json!("other")),
        ("/dropped", json!(1)),
    ] {
        let mut changed = after.clone();
        *changed.pointer_mut(path).unwrap() = v;
        assert!(
            validate(&before, "proof", &report, &changed).is_err(),
            "{path}"
        );
    }
    assert!(Options::try_parse_from(["pair", "--players", "profile", "before"]).is_ok());
    assert!(
        Options::try_parse_from(["pair", "--players", "--dialogue", "profile", "before"]).is_err()
    );
    assert!(
        Options::try_parse_from(["pair", "--players-check", "before", "observation", "after"])
            .is_ok()
    );
    assert!(Options::try_parse_from(["pair", "--players-check", "before", "observation"]).is_err());
    Ok(())
}

#[test]
#[ignore = "Set GATEKIT_BG3_BIN to the verified retail installation's bin directory"]
fn stock_input_and_players() -> Result<()> {
    use gatekit_tadpole::{analysis::disassemble, file::PeFile};
    let path = std::env::var_os("GATEKIT_BG3_BIN").ok_or("Missing verified game directory")?;
    for name in ["bg3_dx11.exe", "bg3.exe"] {
        let mut file = PeFile::open(&Path::new(&path).join(name))?;
        let digest = file.sha256()?.to_ascii_lowercase();
        verify_image(&json!({"image":name,"sha256":digest}))?;
        let input = Input::image(name)?;
        let vk = name == "bg3.exe";
        let local = if vk { 0x1050 } else { 0 };
        let base = if vk { 0xf20 } else { 0 };
        let app = if vk { 0xf70 } else { 0 };
        let mode = if vk { 0xf10 } else { 0 };
        let device = if vk { 0x365e0 } else { 0 };
        let ui = if vk { 0x1070 } else { 0 };
        let op = |file: &mut PeFile, addr| -> Result<_> {
            Ok(disassemble(&file.read_rva(addr, 16)?, addr).remove(0))
        };
        let reference = |file: &mut PeFile, addr| -> Result<u64> {
            let row = op(file, addr)?;
            check(row.text.starts_with("lea "), "Missing getter or label")?;
            row.memory_reference
                .ok_or_else(|| error("Expected an image reference"))
        };
        let mut getters = Vec::new();
        for (entry, label, delta, key, expected) in [
            (
                0x2108414,
                0x2108472,
                base,
                "IsLocalPlayer",
                "movzx eax,byte ptr [rcx+0E0h]",
            ),
            (
                0x21084b5,
                0x210850c,
                base,
                "IsHost",
                "movzx eax,byte ptr [rcx+0F8h]",
            ),
            (0x210854f, 0x21085ad, base, "PeerId", "mov eax,[rcx+110h]"),
            (
                0x21085f0,
                0x2108647,
                base,
                "PlayerId",
                "movzx eax,word ptr [rcx+128h]",
            ),
            (0x2108691, 0x21086e8, base, "UserId", "mov eax,[rcx+140h]"),
            (
                0x141c5b0,
                0x141c5cb,
                local,
                "IsControllerCursorActive",
                "movzx eax,byte ptr [rcx+620h]",
            ),
            (
                0x13d7b19,
                0x13d7b57,
                local,
                "OwnerUserID",
                "mov eax,[rcx+8F0h]",
            ),
            (
                0x13d7e2b,
                0x13d7e47,
                local,
                "IsListening",
                "movzx eax,byte ptr [rcx+9D0h]",
            ),
            (
                0x14e002c,
                0x14e0085,
                local,
                "DialogueCharacter",
                "mov rax,[rcx+48h]",
            ),
            (0x14e0170, 0x14e01c7, local, "Layout", "mov eax,[rcx+68h]"),
        ] {
            let address = reference(&mut file, label + delta)?;
            assert_eq!(
                file.read_rva(address, key.len() + 1)?,
                format!("{key}\0").as_bytes(),
                "{key}"
            );
            let getter = reference(&mut file, entry + delta)?;
            assert_eq!(op(&mut file, getter)?.text, expected, "{key}");
            getters.push(json!({"name":key,"label":format!("{address:x}"),"name_lea":format!("{:x}",label+delta),
              "getter_lea":format!("{:x}",entry+delta),"getter":format!("{getter:x}"),"instruction":expected}));
        }
        let mut sites = Vec::new();
        for (rva, target) in [
            (0x141c9f2 + local, if vk { 0x1664260 } else { 0x16631f0 }),
            (if vk { 0x1664277 } else { 0x1663207 }, 0x2108740 + base),
            (0x5e3f4a + app, 0x5eb490 + mode),
            (0x5e3fa0 + app, 0x5eb2b0 + mode),
            (0x5eb326 + mode, 0x40f4700 + device),
            (0x5eb3f6 + mode, 0x40f4700 + device),
            (0x40f47e8 + device, 0x40f3f70 + device),
        ] {
            let i = op(&mut file, rva)?;
            assert!(i.text.starts_with("call "));
            assert_eq!(i.target, Some(target), "{name} at {rva:x}");
            sites.push(json!({"rva":format!("{rva:x}"),"target":format!("{target:x}")}));
        }
        for (at, expected, prefix) in [
            (0x5e3cbe + app, input.manager, "mov r10,"),
            (0x5e3d0c + app, input.switch, "cmp ["),
            (
                0x5e3f43 + app,
                Roots::image(name)?.client as usize,
                "mov rcx,",
            ),
            (
                0x5e3f99 + app,
                Roots::image(name)?.client as usize,
                "mov rcx,",
            ),
            (0x5eb2f5 + mode, input.manager, "mov rsi,"),
            (0x5eb498 + mode, input.manager, "mov rbp,"),
            (0x5eb319 + mode, input.switch, "mov byte ptr "),
            (0x5eb4fb + mode, input.switch, "mov byte ptr "),
            (0x15fdbd4 + ui, input.ui.resources, "mov rax,"),
            (0x15fdc0d + ui, input.ui.players, "mov rax,"),
            (0x15fdca5 + ui, input.manager, "add r10,"),
        ] {
            let i = op(&mut file, at)?;
            assert!(i.text.starts_with(prefix));
            assert_eq!(i.memory_reference, Some(expected as u64));
            if at == 0x5eb319 + mode {
                assert!(i.text.ends_with(",1"));
            }
            if at == 0x5eb4fb + mode {
                assert!(i.text.ends_with(",0"));
            }
            sites.push(json!({"rva":format!("{at:x}"),"instruction":i.text}));
        }
        for (at, expected) in [
            (0x5e3c60 + app, "test dl,dl"),
            (0x5e3cca + app, "mov r8d,[r10+19Ch]"),
            (0x5e3cd9 + app, "mov r9,[r10+190h]"),
            (0x5eb30e + mode, "mov r15d,3"),
            (0x5eb324 + mode, "xor edx,edx"),
            (0x5eb388 + mode, "cmp rdx,0Ah"),
            (0x40f473a + device, "cmp ax,7"),
            (0x40f474d + device, "lea r10,[rsi+19h]"),
            (0x40f4759 + device, "mov r8d,[rdi+r10*8+0Ch]"),
            (0x40f4770 + device, "cmp [r9+rax*2],dx"),
            (0x40f4793 + device, "mov ecx,[rdi+rsi*4+388h]"),
            (0x40f47f3 + device, "mov [rdi+rsi*2+398h],bx"),
            (0x15fdbde + ui, "mov rdx,[rax+130h]"),
            (0x15fdbee + ui, "movzx r8d,word ptr [rcx+1C8h]"),
            (0x15fdc14 + ui, "cmp [rax+74h],esi"),
            (0x15fdc19 + ui, "mov rax,[rax+78h]"),
            (0x15fdc25 + ui, "cmp [rcx+8],sil"),
            (0x15fdc53 + ui, "movzx r8d,word ptr [rcx+0Ah]"),
            (0x15fdc36 + ui, "mov ecx,[rdx+2D88h]"),
            (0x15fdc44 + ui, "cmp ecx,1"),
            (0x15fdc5a + ui, "mov r9,[rdx+2DA8h]"),
            (0x15fdc61 + ui, "mov eax,[r9+34h]"),
            (0x15fdc6d + ui, "movsx rax,r8w"),
            (0x15fdc71 + ui, "div rcx"),
            (0x15fdc74 + ui, "mov rax,[r9+38h]"),
            (0x15fdc83 + ui, "cmp r8w,[rdx+8]"),
            (0x15fdcd2 + ui, "movzx eax,byte ptr [rdx+10h]"),
            (0x15fdc94 + ui, "movsx r10,al"),
            (0x15fdc9d + ui, "add r10,19h"),
            (0x15fdca1 + ui, "shl r10,4"),
            (0x15fdcac + ui, "mov r8d,[r10+0Ch]"),
            (0x15fdcc2 + ui, "cmp [r9+rcx*2],dx"),
            (0x15fdce0 + ui, "cmp rdx,0Ah"),
        ] {
            let i = op(&mut file, at)?;
            assert_eq!(i.text, expected, "{name} {at:x}");
            sites.push(json!({"rva":format!("{at:x}"),"instruction":expected}));
        }
        println!(
            "{}",
            json!({"image":name,"sha256":digest,"rvas":"hex","properties":getters,"sites":sites})
        );
    }
    Ok(())
}
