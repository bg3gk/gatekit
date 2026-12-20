# Session controller qualification

The Windows x64 adapter uses the renderer’s verified stock SDL 2.30.6
library through dynamic API v1. The Host changes the
application dispatch table only for developer launches. It does not
install a driver, change a background input hint or replace the SDL DLL.

## Exercise the input path

Run the following from the workspace root without a game or an SDK.

~~~text
cargo test --locked --offline -p gatekit-host --lib virtual_input::
cargo test --locked --offline -p gatekit-host --lib developer::input::
cargo run --locked --offline -p gatekit-workbench --bin gatekit-ui -- controller-fixture
cargo run --locked --offline -p gatekit-workbench --bin gatekit-ui -- layout-fixture
~~~

The simulated devices check ownership, held controls, neutral release
and instance retirement. The bridge reads the example commands in
[Developer sessions](../../../../DEVELOPER.md#session-local-controllers).
The [layout fixtures](../../../../UI.md#check-layout-ownership) exercise
mode requests, automatic switching, locked layouts and release. Their
JSON receipts describe simulated controls.

## Check the library

Set `GATEKIT_STOCK_SDL` to the absolute path to a detached copy of the
game's unmodified `SDL2.dll`. Set `GATEKIT_SDL_PROCS` to the unmodified
[release-2.30.6 procedure list](https://raw.githubusercontent.com/libsdl-org/SDL/release-2.30.6/src/dynapi/SDL_dynapi_procs.h).
Use an ordinary terminal with no launch plan or SDL override. Disconnect
other controllers for the two-player check.

~~~text
cargo test --locked --offline -p gatekit-host --lib virtual_input::pad:: -- --include-ignored --nocapture
~~~

The tests pin the stock DLL and the header by SHA-256. They compare the
98 selected slots with the Windows table of 844 entries, including every
function that accepts a controller or joystick handle. The fixture calls
`SDL_JoystickAttachVirtual` with six axes and 21 buttons. The verified game
library returns -1 and reports that it lacks virtual-joystick support.
This corresponds to the disabled-driver branch in upstream
[SDL_joystick.c](https://github.com/libsdl-org/SDL/blob/release-2.30.6/src/joystick/SDL_joystick.c#L915-L927).

The test runs in a dedicated child process to isolate the SDL lifetime
and the dispatch table from parallel tests. It requests a separate table from that DLL and installs the
same adapter used by the Host. It opens two controllers in the test
process, compares state with event delivery, retires one device, checks
the surviving instance after reindexing and reconnects the first player.
An existing native joystick prevents attachment. Simulated hotplug
retires both software devices. The fixture checks the original device
count before quitting SDL. It establishes no game action, split-screen
join, physical controller behavior or active input layout.

## Check a running game

Use a private profile with a test copy of the campaign. Follow the
[connection instructions](../../../../DEVELOPER.md#connect-to-the-game)
for `gatekit-dev`. Keep the same connection open for both players. No
diagnostic package or alternate SDL library is required.

1. Query player 0, attach the controller and wait for the game to open it.
   Record the reported instance. Test a digital button or a trigger and
   verify the layout and action on a fresh frame.
2. Repeat the query and attachment for player 1. Confirm that the player
   and instance differ from the first. To request a local join, hold
   button 6 (Start) briefly on player 1. Verify the invitation before
   accepting with button 0 (A) on player 0. Check both views independently.
3. Release the controls, detach each owned device and verify the next
   state. Reacquire the current surface generation after each transition.
   Check that the next attachment uses a fresh instance.

These checks exercise virtual devices. Record a physical controller or
an engine mode request separately. Do not infer a join from a completed
input ticket or a controller layout alone.

## Lifetime and isolation

- All controller and joystick tokens point into a fixed Host allocation.
  The application can only use them with the public SDL interface. No
  token reaches SDL internals. Each attachment consumes a fresh pair.
  A session accepts up to 4,096 attachments.
- Each device belongs to one local player. Device indices can change
  after removal. Movement, button and removal events use instance IDs.
  The application must open a controller before it can receive input.
  Unsupported output, sensor and haptic operations never reach a driver.
- The SDL polling boundary publishes the latest contributions as one
  batch. Controller triggers use 0 through 32,767. Raw joystick triggers
  use the full signed 16-bit range, following the
  [SDL axis contract](https://wiki.libsdl.org/SDL2/SDL_GameControllerGetAxis).
  Only changed inputs produce events. Retirement publishes neutral
  transitions for previously held controls.

The Rust declarations are an independent implementation of the public
SDL ABI. The [SDL license](https://github.com/libsdl-org/SDL/blob/release-2.30.6/LICENSE.txt)
covers the upstream library and headers. The fixtures use them in place.
