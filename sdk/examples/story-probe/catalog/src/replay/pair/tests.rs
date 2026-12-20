use super::*;

const ACTOR: &str = "12340000-1111-2222-3333-123412341234";
const DAGGER: &str = "12340000-1111-2222-3333-123412341235";

#[test]
fn require_one_authorized_pair_and_both_absences_on_reload() {
    let c: Value = serde_json::from_str(FIXTURE).unwrap();
    let mut pair = Comparison::default();
    let mut spawn = Temporary::default();
    let origin = &c["initial_inventory"]["Dagger"];
    let control = json!({"IsControlled":1,"IsOnStage":1,"IsInCombat":0,"melee_main":origin,
        "owner":c["host"],"count":1,"instance":origin,"template":Item::Dagger.root()});
    let point = json!([2, 3, 4]);
    let ready = json!({"actor":{"step":"Ready","control":control,"manual":true,"template":TEMPLATE,
        "completed":true,"point":point},"staging":{"valid":point}});
    spawn.sample(1, &ready).unwrap();
    pair.sample(1, &ready, &c).unwrap();
    assert!(pair.finish(&spawn, "daggers-ready", &c).is_err());
    pair.enter(&json!({"campaign_matched":true,"world":1}))
        .unwrap();
    pair.finish(&spawn, "daggers-ready", &c).unwrap();
    let request = json!({"phase":"Request","world":1,"accepted":true,"selector":1});
    let mut wrong = request.clone();
    wrong["selector"] = json!(2);
    assert!(pair.accept(&mut spawn, &wrong, &c).is_err());
    pair.accept(&mut spawn, &request, &c).unwrap();
    assert!(pair.accept(&mut spawn, &request, &c).is_err());
    assert!(pair.finish(&spawn, "daggers-ready", &c).is_err());
    let items = ITEMS.map(|role| {
        let name = format!("{role:?}");
        let id = &c["initial_inventory"][&name];
        json!({"role":name,"count":u32::from(id.is_string()),"template":role.root(),
            "instance":id,"owner":c["host"],"actual":role.root()})
    });
    let mut command = json!({"host":{"GetHostCharacter":c["host"],"GetRegion":c["region"],"GetUserCount":1,
        "IsPlayer":1,"GetPosition":[0,3,6],"IsControlled":1,
        "inventory":{"completed":true,"experiment":c["name"],"items":items}},"control":control,
        "phase":"Creating","step":"CreateAt","instance":ACTOR,"template":TEMPLATE,"point":point,"completed":true});
    pair.accept(
        &mut spawn,
        &json!({"instance":ACTOR,"event":"EnteredLevel","value":TEMPLATE}),
        &c,
    )
    .unwrap();
    pair.accept(&mut spawn, &command, &c).unwrap();
    pair.accept(
        &mut spawn,
        &json!({"instance":ACTOR,"event":"EntityEvent","value":crate::spawn::FINISHED}),
        &c,
    )
    .unwrap();
    command["phase"] = json!("Verifying");
    command["step"] = json!("GetPosition");
    command["GetPosition"] = point;
    command["GetRegion"] = c["region"].clone();
    command["GetTemplate"] = json!(TEMPLATE);
    for name in ["IsOnStage", "IsCharacter", "Exists"] {
        command[name] = json!(1);
    }
    pair.accept(&mut spawn, &command, &c).unwrap();
    let mut added = json!({"instance":ACTOR,"event":"TemplateAddedTo","item":origin,"value":Item::Dagger.root()});
    assert!(pair.accept(&mut spawn, &added, &c).is_err());
    added["item"] = json!(DAGGER);
    pair.accept(&mut spawn, &added, &c).unwrap();
    assert!(pair.accept(&mut spawn, &added, &c).is_err());
    command["phase"] = json!("Give");
    command["item"] = json!({"count":0});
    for name in ["IsPlayer", "IsControlled", "IsInCombat"] {
        command[name] = json!(0);
    }
    pair.accept(&mut spawn, &command, &c).unwrap();
    assert!(pair.accept(&mut spawn, &command, &c).is_err());
    command["phase"] = json!("Equip");
    command["item"] =
        json!({"count":1,"instance":DAGGER,"owner":ACTOR,"template":Item::Dagger.root()});
    pair.accept(&mut spawn, &command, &c).unwrap();
    command["phase"] = json!("Check");
    command["item"]["melee_main"] = json!(DAGGER);
    assert!(pair.accept(&mut spawn, &command, &c).is_err());
    let equipped = json!({"instance":ACTOR,"event":"Equipped","item":DAGGER});
    pair.accept(&mut spawn, &equipped, &c).unwrap();
    let mut displaced = command.clone();
    displaced["control"]["melee_main"] = json!(DAGGER);
    assert!(pair.accept(&mut spawn, &displaced, &c).is_err());
    pair.accept(&mut spawn, &command, &c).unwrap();
    pair.finish(&spawn, "daggers-equipped", &c).unwrap();
    assert!(pair.finish(&spawn, "daggers", &c).is_err());
    let mut restored = json!({"actor":{"completed":true,"step":"Restored","IsControlled":1,"control":control,
        "Exists":0,"instance":ACTOR,"temporary_item":{"instance":DAGGER,"Exists":1}}});
    spawn.sample(2, &restored).unwrap();
    assert!(pair.sample(2, &restored, &c).is_err());
    restored["actor"]["temporary_item"]["Exists"] = json!(0);
    pair.sample(2, &restored, &c).unwrap();
    assert_eq!(
        pair.finish(&spawn, "daggers", &c).unwrap()["daggers"]["temporary"],
        DAGGER
    );
}
