//! Command descriptions for the existing typed input methods. Each source
//! keeps its own SDK types and method names but shares one command grammar.
use super::*;

const KEYBOARD: &str = "One offline keyboard player or the menu. Check the current game bindings. Quick input commands close Console before sampling the game.";
const MOUSE: &str = "Visible, --hidden or --inactive. One offline keyboard player or the menu. Recompute points after a resize.";
const PAD: &str = "Visible, --hidden or --inactive. Virtual slot 0 or 1. Observe opening, player assignment and layout separately.";
const FOCUS: &str = "One offline keyboard player in a world. Replace the example key with the observed key of the intended text box. Text requires current focus.";
const ERRORS: &str = "Busy can mean an empty reader, pending sample or occupied device. On Changed stop the reader and obtain a fresh baseline. Stale rejects a changed recipient, retired handle or different owner. Never replay after Unknown or OutcomeUnknown.";

macro_rules! operation {
    ($id:ident, $owner:ident::$method:ident, $name:expr, $kind:literal, $params:expr,
     $ty:ident $(as $public:literal)?, $summary:expr, $conditions:expr, $result:expr,
     $args:expr, $example:expr, $script:expr) => {
        #[doc = $summary]
        pub const $id: Operation = Operation {
            character: false,
            name: $name,
            kind: $kind,
            owner: stringify!($owner),
            native_method: stringify!($method),
            parameters: $params,
            output_type: query!(@name $ty $(as $public)?),
            output_fields: operation!(@fields $ty),
            platform: steam_platform!(),
            summary: $summary,
            conditions: $conditions,
            result: $result,
            errors: ERRORS,
            console_example: concat!($name, $args),
            example: $example,
            script_method: Some(stringify!($method)),
            script: Some(concat!(":task\n", $script)),
        };
    };
    (@fields InputStatus) => { &[] };
    (@fields $ty:ident) => { $ty::LAYOUT.fields };
}

operation!(
    INPUT_MOUSE,
    Input::mouse,
    "inapi.input.mouse",
    "query",
    &[],
    MouseState,
    "Read the virtual pointer and current recipient.",
    MOUSE,
    "Logical window units increase right and down from (0,0). The last point is (width-1,height-1). Buttons reflect all virtual holds.",
    "",
    "let state = game.input().mouse()?;",
    "let state = game.input().mouse().await?;\nemit(format!(\"{},{}\", state.x, state.y));"
);
operation!(
    INPUT_PAD,
    Input::pad,
    "inapi.input.pad",
    "query",
    &["slot"],
    PadState,
    "Read one virtual controller slot.",
    PAD,
    "Device zero means disconnected. Opened 1 means the game opened the device. Layout 1 is keyboard and 2 is controller. Local zero is unassigned or unknown.",
    " [0]",
    "let state = game.input().pad(0)?;",
    "let state = game.input().pad(0).await?;\nemit(format!(\"{:?}\", state));"
);
operation!(INPUT_FOCUS, Ui::focus, "inapi.input.focus", "query", &["key"],
    FocusRow as "UiFocus", "Read focus on the selected text box.", FOCUS,
    "The shared visual key identifies the field. The player and actor identify the user. Keep the whole observation for sending text.",
    r#" [{"generation":"1","id":"2","player":0}]"#,
    "let key = gatekit_sdk::inapi::UiKey { generation: 1, id: 2, player: 0 };\nlet state = game.ui().focus(key)?;",
    "let key = UiKey { generation: 1, id: 2, player: 0 };\nemit(game.ui().focus(key).await?.focused);");

macro_rules! stream {
    ($source:literal, $conditions:expr, $owner:ident, $watch_ty:ident, $state:ident $(as $public:literal)?,
     $arm:ident => $watch:ident, $read:ident => $next:ident, $close:ident => $stop:ident,
     $params:expr, $args:literal, $client:literal, $target:literal) => {
        stream!(@define $source, $conditions, $owner, $watch_ty, $state $(as $public)?,
            $arm => $watch, $read => $next, $close => $stop, $params, $args,
            concat!("use gatekit_sdk::inapi::*;\nlet input = game.", $client, "();\nlet watch = input.", stringify!($watch), "(", $target, ")?;\n",
                "let state = input.", stringify!($next), "(watch);\ninput.", stringify!($stop), "(watch)?;"),
            concat!("let input = game.", $client, "();\nlet watch = input.", stringify!($watch), "(", $target, ").await?;\n",
                "let state = input.", stringify!($next), "(watch).await;\ninput.", stringify!($stop), "(watch).await?;\nemit(format!(\"{:?}\", state?));"));
    };
    (@define $source:literal, $conditions:expr, $owner:ident, $watch_ty:ident, $state:ident $(as $public:literal)?,
     $arm:ident => $watch:ident, $read:ident => $next:ident, $close:ident => $stop:ident,
     $params:expr, $args:literal, $native:expr, $script:expr) => {
        operation!($arm, $owner::$watch, concat!("inapi.input.",$source,".watch"), "subscription",
            $params, $watch_ty, concat!("Start a ", $source, " watch."), $conditions,
            "Keep the whole watch. Consume its first sample with .next before acting. Each watch holds up to 16 observations.",
            $args, $native, $script);
        operation!($read, $owner::$next, concat!("inapi.input.",$source,".next"), "query",
            &["watch"], $state $(as $public)?, concat!("Take the next ", $source, " observation."), $conditions,
            "Returns the initial sample or one change. Transitions between samples can merge. Tools returns Busy on an empty watch. A task awaits publication.",
            stream!(@handle $source), $native, $script);
        operation!($close, $owner::$stop, concat!("inapi.input.",$source,".stop"), "unsubscribe",
            &["watch"], $watch_ty, concat!("Stop this ", $source, " watch."), $conditions,
            "Echoes the stopped watch. Unread observations are lost. Cancel held controls separately.",
            stream!(@handle $source), $native, $script);
    };
    (@handle $source:literal) => {
        concat!(r#" [{"session":"1","source":""#, $source, r#"","kind":"watch","id":"2"}]"#)
    };
}

stream!("keyboard", KEYBOARD, Input, KeyboardWatch, KeyboardState,
    INPUT_KEYBOARD_WATCH => watch, INPUT_KEYBOARD_NEXT => next, INPUT_KEYBOARD_STOP => stop,
    &[], "", "input", "");
stream!("mouse", MOUSE, Input, MouseWatch, MouseState,
    INPUT_MOUSE_WATCH => watch_mouse, INPUT_MOUSE_NEXT => next_mouse, INPUT_MOUSE_STOP => stop_mouse,
    &[], "", "input", "");
stream!("pad", PAD, Input, PadWatch, PadState,
    INPUT_PAD_WATCH => watch_pad, INPUT_PAD_NEXT => next_pad, INPUT_PAD_STOP => stop_pad,
    &["slot"], " [0]", "input", "0");
stream!("focus", FOCUS, Ui, UiFocusWatch, FocusRow as "UiFocus",
    INPUT_FOCUS_WATCH => watch_focus, INPUT_FOCUS_NEXT => next_focus, INPUT_FOCUS_STOP => stop_focus,
    &["key"], r#" [{"generation":"1","id":"2","player":0}]"#, "ui",
    "UiKey { generation: 1, id: 2, player: 0 }");

macro_rules! action {
    ($source:literal,$conditions:expr,$ticket:ident,$submit:ident => $send:ident,
     $owner:ident, $get:ident => $status:ident, $withdraw:ident => $cancel:ident,
     $summary:literal,$result:literal,$args:literal, $native:literal,$script:literal,$cancel_script:literal) => {
        operation!($submit, Input::$send, concat!("inapi.input.",$source,".send"), "input",
            &["state","action"], $ticket, $summary, $conditions,
            concat!($result, " Keep the ticket for .status and .cancel. Check the game effect independently."),
            $args, $native, $script);
        operation!($get, $owner::$status, concat!("inapi.input.",$source,".status"), "query",
            &["ticket"], InputStatus as "InputStatus", concat!("Check a ",$source," delivery ticket."), $conditions,
            "Pending, Held, Released, Rejected with error or Unknown. Released ends virtual input and includes dispatched text. A game effect needs a separate observation.",
            action!(@handle $source), $native, $script);
        operation!($withdraw, $owner::$cancel, concat!("inapi.input.",$source,".cancel"), "cancel",
            &["ticket"], $ticket, concat!("Withdraw or release this ",$source," request."), $conditions,
            "Echoes the ticket on acknowledgement. Inspect .status for delivery. The task example submits a real action before requesting cancellation. Already delivered events cannot be recalled.",
            action!(@handle $source), concat!("let cancel = |ticket| game.", action!(@api $owner), "().", stringify!($cancel), "(ticket);"), $cancel_script);
    };
    (@api Input) => { "input" };
    (@api Ui) => { "ui" };
    (@handle $source:literal) => {
        concat!(r#" [{"session":"1","source":""#, $source, r#"","kind":"ticket","id":"4"}]"#)
    };
}

action!("keyboard", KEYBOARD, KeyTicket, INPUT_KEYBOARD_SEND => chord,
    Input, INPUT_KEYBOARD_STATUS => status, INPUT_KEYBOARD_CANCEL => cancel,
    "Send one key or chord to the observed recipient.",
    "Use Key names with optional modifiers in press order and hold (default false). A widget name requests a fresh matching observation. Pass the whole state to require the same revision.",
    r#" ["LoadGame",{"key":"Escape"}]"#,
    r#"let input = game.input();
let state = input.keyboard()?;
if state.surface_name()? == "LoadGame" {
    let ticket = input.chord(state, &[], gatekit_sdk::inapi::Key::Escape, false)?;
    client.log(&format!("{:?}", input.status(ticket)?));
}"#,
    r#"let input = game.input();
let watch = input.watch().await?;
let state = input.next(watch).await?;
if state.surface_name()? == "LoadGame" {
    let ticket = input.chord(state, &[], Key::Escape, false).await?;
    let changed = input.next(watch).await?;
    emit(changed.surface_name()?);
    let status = input.status(ticket).await?;
    emit(format!("{status:?}"));
}
input.stop(watch).await?;"#,
    r#"let input = game.input();
let watch = input.watch().await?;
let row = input.next(watch).await?;
if row.surface_name()? == "HotBar" {
    let ticket = input.hold(row, Key::LeftAlt).await?;
    let changed = input.next(watch).await?;
    emit(changed.surface_name()?);
    let release = input.cancel(ticket).await;
    emit(format!("{release:?} {:?}", input.status(ticket).await?));
}
input.stop(watch).await?;"#);

action!("mouse", MOUSE, MouseTicket, INPUT_MOUSE_SEND => send_mouse,
    Input, INPUT_MOUSE_STATUS => mouse_status, INPUT_MOUSE_CANCEL => cancel_mouse,
    "Send an ordered virtual mouse gesture.",
    "Pass a full observation or a widget name to sample that recipient again. Use 1 to 16 move, relative or wheel pairs and down, up or double_click with left, middle, right, x1 or x2. An unmatched down holds its button.",
    r#" ["MainMenu",[{"move":[640,360]}]]"#,
    r#"let input = game.input();
let row = input.mouse()?;
let step = gatekit_sdk::inapi::MouseAction::Move(row.width/2, row.height/2);
let ticket = input.send_mouse(row, &[step])?;
client.log(&format!("{:?}", input.mouse_status(ticket)?));"#,
    r#"let input = game.input();
let watch = input.watch_mouse().await?;
let row = input.next_mouse(watch).await?;
if (row.x, row.y) != (row.width/2, row.height/2) {
    let step = MouseAction::Move(row.width/2, row.height/2);
    let ticket = input.send_mouse(row, &[step]).await?;
    let changed = input.next_mouse(watch).await?;
    emit(format!("{},{}", changed.x, changed.y));
    emit(format!("{:?}", input.mouse_status(ticket).await?));
}
input.stop_mouse(watch).await?;"#,
    r#"let input = game.input();
let watch = input.watch_mouse().await?;
let row = input.next_mouse(watch).await?;
let step = MouseAction::Move(row.width/2, row.height/2);
let ticket = input.send_mouse(row, &[step]).await?;
let cancel = input.cancel_mouse(ticket).await;
emit(format!("{cancel:?} {:?}", input.mouse_status(ticket).await?));
input.stop_mouse(watch).await?;"#);

action!("pad", PAD, PadTicket, INPUT_PAD_SEND => send_pad,
    Input, INPUT_PAD_STATUS => pad_status, INPUT_PAD_CANCEL => cancel_pad,
    "Connect, disconnect or control a virtual pad.",
    "Connect accepts a slot number to sample a free slot again. Use the full observation for disconnect, tap with a PadButton name or set with a PadSample. Omitted controls reset to zero. Wait for opened before tap or set.",
    r#" [0,"connect"]"#,
    r#"let input = game.input();
let row = input.pad(0)?;
let ticket = input.send_pad(row, gatekit_sdk::inapi::PadAction::Connect)?;
client.log(&format!("{:?}", input.pad_status(ticket)?));"#,
    r#"let input = game.input();
let watch = input.watch_pad(0).await?;
let row = input.next_pad(watch).await?;
if row.device == 0 {
    let ticket = input.send_pad(row, PadAction::Connect).await?;
    let changed = input.next_pad(watch).await?;
    emit(changed.opened);
    let status = input.pad_status(ticket).await?;
    emit(format!("{status:?}"));
}
input.stop_pad(watch).await?;"#,
    r#"let input = game.input();
let watch = input.watch_pad(0).await?;
let row = input.next_pad(watch).await?;
if row.device == 0 {
    let ticket = input.send_pad(row, PadAction::Connect).await?;
    let cancel = input.cancel_pad(ticket).await;
    emit(format!("{cancel:?} {:?}", input.pad_status(ticket).await?));
}
input.stop_pad(watch).await?;"#);

action!("focus", FOCUS, UiInputTicket, INPUT_FOCUS_SEND => text,
    Ui, INPUT_FOCUS_STATUS => input_status, INPUT_FOCUS_CANCEL => cancel_input,
    "Commit text to the observed focused field.",
    "Pass a full focus observation or the visual key to check focus again on that exact field. Send 1 to 128 printable UTF-8 bytes. Verify the field with inapi.ui.read. A partial write is unknown.",
    r#" [{"generation":"1","id":"2","player":0},"Potion"]"#,
    r#"let key = gatekit_sdk::inapi::UiKey { generation: 1, id: 2, player: 0 };
let row = game.ui().focus(key)?;
let ticket = game.input().text(row, "Potion")?;
client.log(&format!("{:?}", game.ui().input_status(ticket)?));"#,
    r#"let key = UiKey { generation: 1, id: 2, player: 0 };
let ui = game.ui();
let watch = ui.watch_focus(key).await?;
let row = ui.next_focus(watch).await?;
if row.focused {
    let ticket = game.input().text(row, "Potion").await?;
    emit(format!("{:?}", ui.read(key).await?.nodes.first().and_then(|node| node.field.as_deref())));
    let status = ui.input_status(ticket).await?;
    emit(format!("{status:?}"));
}
ui.stop_focus(watch).await?;"#,
    r#"let key = UiKey { generation: 1, id: 2, player: 0 };
let ui = game.ui();
let watch = ui.watch_focus(key).await?;
let row = ui.next_focus(watch).await?;
if row.focused {
    let ticket = game.input().text(row, "Potion").await?;
    let cancel = ui.cancel_input(ticket).await;
    emit(format!("{cancel:?} {:?}", ui.input_status(ticket).await?));
}
ui.stop_focus(watch).await?;"#);
