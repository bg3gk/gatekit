# BG3 runtime notes

Match the full [catalog](catalog.jsonl) SHA-256. Run
`candlekeep --db CATALOG show ck:ID` for the binding, evidence and
exclusions. RVAs and offsets are hexadecimal. Paired RVAs list DX11
first, then Vulkan. Unless stated otherwise the build is Steam 27290467.

## Physical profile startup

`GetFileAttributesW` checks extended-length absolute paths before
directory creation. The call sites are 40E656F / 411CB1F, 40E919D /
411F77D and 40E9CAF / 412028F. On DX11 a denied query for an existing
ancestor of Home can lead to a creation attempt and FileSystem error.

An empty `ModCrashSanityCheck` can suppress selected modules before
server startup. In Vulkan the directory check at 411F5D0 sets a flag
at 411F6DD consumed at 3BC9E7F for Continue and explicit slots. Reading
a mod PAK and `Public/profile8.lsf` can precede a rewrite of
`Public/modsettings.lsx` retaining only GustavX. Check the loaded list.

## Reproduce the system observations

For `ck:155–158`, resolve the current ID in the named system registration.
The client world directory pointer is at +30 and its count at +3C.
Each F8-byte row holds the instance at +0, ID at +8 and update at +18.
Compare RCX to the instance and RDX to the world. The next frame was
40184C9 / 401B8E9. Visibility can run separately from the other systems.

## Client equipment on two actors

Use [paired gear](../../tadpole/examples/paired_gear.md) with `ck:206–211`.
In Basic_Level_A a Dagger moved from `Dummy_Sheath → Dummy_Sheath_Hip_L`
to `Dummy_Attachment → Dummy_R_Hand` (bones 1 → 26 and 2 → 68).
Resolve the full part handle and rig again after each switch. An address
can recur with a different skeleton. Check cinematic copies separately
using `findings bg3.equipment.cinematic.ranged-main-hand`. Never force
publication through `VisualsDesiredStateComponent`.

Compare shield motion in its own anchor frame. On Astarion rig
`58047479-d2b9-3711-5748-71c5490bc083` with shield
`c8f65c0d-2cb5-42e4-b84a-7bbe5804e888` a stowed main hand crossbow
drifted 75.568 mm between neutral controls on Vulkan.

## Inactive window clock

At `ck:159–160` compare the counter delta to elapsed engine time within
one generation. This measures application updates. A minimized Vulkan
window can withdraw its surface. Recheck presentation separately.

## DX11 application HDR state

For `ck:161–165` compare the [DXGI control](../../game/CAPTURE.md#ten-bit-dx11-control)
with module SHA-256
`a094cbad0f30802eff05fca7299e704d7dc7b54b1696eb0a504b9312598a1cd3`.
On that DLL, Present, ResizeBuffers and SetColorSpace1 have RVAs
81F0, 37700 and 48180. BG3's caller counter at owner +4280 can advance
even when Frame returns without presenting.

From the call at 4092D28 check interface `3d585d5a-bd4a-489e-b1f4-3dbcb6452ffb`.
The HRESULT checks at 409272E, 409274C and 409276E correspond to method
offsets 128, 130 and 140. Check the support bit at 4092732. Failure
clears BL at 4092772. The 28 metadata bytes at owner +43BC can persist
in SDR. Neither format 24 nor the metadata proves active HDR.

## Save and world identity

| Site | DX11 RVA | Vulkan RVA |
| --- | --- | --- |
| Client state name switch | 180B990 | 180C6A0 |
| Server state name switch | 2A7A1C8 | 2A7A0D8 |
| Client Save state Enter | 4252EC0 | 4289730 |
| Client Save ownership check | 4253645 | 4289EB5 |
| Save message table | 5552D20 | 5567930 |
| Save completion | 17D4120 | 17D5190 |
| Completion ownership check | 17D4142 | 17D51B2 |
| Save index append | 17D8C2A | 17D9C7A |

For `ck:166–181`, the state pointer stores end at server 2A37F47 /
2A37E57 and client 17EF016 / 17EFBB6. The original RunningListener
bytes are `83 7a 04 12 0f 94 c0 88 81 30 01 00 00 b0 01 c3`. Both
quickload and leaving for the menu can begin with 18 → 22.
Check the client state's machine back-reference at +8 and ID at +10.
The client world has an active byte at +191 and storage at +210.
The Running entry store at +192 need not persist.

The message receiver table is at 56A8400 / 56BD060. Check the actual
peer array and slot +8. For message 9D, R9+98 is zero at save stage 0
and matches SaveTime at stages 1 and 3. On load it matches at stages 0
and 3. The terminal byte at +150 is 1 on save and 0 on load.

The loaded record at `ck:26` +100 can still describe the old slot after
a new save. Its string length and capacity at +10 and +14 count bytes.
Time is at +68. Resolve manager +154 and +158 through `ck:152` to
GameSessionID and GameID. Compare client +D4 and the archive metadata.
Numeric keys can recur across processes. On Vulkan the new save's
R9+84 and +88 matched the index before the loaded record changed.
Check manager +70 (pointer), +78 (capacity), +7C (count) and stride 128.
Capacity below 16 bytes selects inline slot text. On successful completion
the manager clears +F8 for load or +F9 for save and sets +FD. The appended
record's +120 byte can be clear in a reconstructed index after restart.

## Story dispatch

Use the [Story Probe](../../../sdk/examples/story-probe/README.md) for
`ck:182–205`. On menu load a mapping without gameplay events can precede
the mapping with LevelGameplayStarted. Verify the current row's name,
handle, arity and output ownership. Never free a borrowed string result.
`TeleportTo` (80001019) and `GetDistanceTo`
(8000110A) share a virtual table despite their different signatures.
In local split screen the server check excludes phases 0, 1 and 4.
It cannot identify player count or a remote role.

| Executable site | DX11 RVA | Vulkan RVA |
| --- | --- | --- |
| GetFunctionMappings wrapper | 3820D00 | 3820C30 |
| Mapping consumer target | 38205A0 | 38204D0 |
| FreeFunctionMappings call / import | 3820F1F / 524B9C8 | 3820E4F / 52629C0 |
| RegisterDIVFunctions call / import | 3821B89 / 524BA48 | 3821AB9 / 5262A40 |
| DIV handle encoding | 3824800 | 3824730 |
| Call argument conversion / dispatch | 38248E1 / 3824917 | 3824811 / 3824847 |
| Query tail target | 3824150 | 3824080 |
| Event queue dispatch | 3825540 | 3825470 |
| Alternate ResetEventParaScratch call | 2AAAD1E | 2AAAC2E |
| Server pointer load | 5CD1CE | 5CE13E |

RegisterDIVFunctions receives [R12+10] in RCX and the callback block
in RDX. The handle is `0x80000000 | (ordinal << 3) | kind` with kinds
1, 2 and 3 for calls, queries and events. The query tail extracts
`(EDX >> 3) & 0x1FFFFFF`. The event count at queue +1C belongs to
the queue at wrapper +C0. The reset tail stack continues through
2FFE75C / 2FFE5BC and 2A380F5 / 2A38005.

On both images LevelLoaded occurred at server status 11. SavegameLoaded
and LevelGameplayStarted occurred at 13. The latter carried tags 4 and 1
with bytes 1 and 0 at argument +12. On Vulkan, events 8000219B, 80000793
and 800007BB had first tag 6. Events 800021F3 and 80002203 had 5.
All had +12 set. Query handles 8000179A, 80000B4A, 80000C5A,
80000D42, 80000D4A and 80000C0A had first tag 5 and +12 clear.
The declaration alone does not establish a runtime argument's tag.

### Osiris descriptors

In Osiris.dll, GetOsirisObject (48DD0) and GetAllocator (48DE0) load
903B0 and 903B8. NoStoryLoaded (42A10) checks the dword at `[90390]+3FF0`
and pointer at `[owner+8]+10` for zero. GetFunctionMappings writes name,
handle, arity and type pointer at 3E6CF, 3E6D6 or 3E6F4, 3E70F and
3E734 respectively. Tags are copied at 3E766. FreeFunctionMappings
at 3E3C0 ends the borrowed row lifetime.

The callback load and call sites are 31636 and 31643 for slot 88C78,
54617 and 54621 for 88C80. The command caller releases its chain at
3164B. For query strings check the output bitmap at 54650–5466A,
types 4 and 5 at 54679–54696, payload read at 546C7 and destruction
at 5499B–549E4. See `ck:193–195` for the intervening copy.

The constructor at 50C40 clears link, payload, tag and ownership.
SetType (50C20) stores DX and clears the payload. AllocateExternalEventString
(502B0) stores a pointer at +8 and sets +12. Destruction frees linked
successors through 6910. A borrowed GetRegion output reaching the allocator
at 50CAE indicates lost ownership. The invalid free at 50CB1 involved
DX11 4170783 and 4175721. Check cleanup on owned test descriptors only.

### Osiris query conversion

The function table is at 88CA8 and the node database at 91420 (alias
91540). Check the one-based ID bounds at AB2F–AB5F and 4523E–452B7.
At 3E6AD follow tree entry +40 to function type +24, signature +18
and name at signature +8. At 3E747–3E773 check the circular parameter
list's previous links at +8 and tags at +10.

The query table's +20 method at 54820 keeps node, tuple and adapter ID
in R15, R12 and ESI. At 54879 and 5487C it forms `8 * (ESI - 1)`.
The call at 5489C to 5B690 uses adapter +18, tuple capacity +84,
variable index at element +A and validity bit 8 at +B. The definition
table's +20 method is BD80.

In Basic_Level_A the three-argument identity adapters have column bytes
`00 01 02 FF 00` and `00 01 02 00 00`. Only the first three contribute.
Check the 0xB8-byte row, reverse pairs at node +1A/+1B and empty constants.
The loop at 5B6C2–5B6CA reads columns at 5B6E4 and advances through
the signature at 5BAF6–5BB14.

At 548A1 R14 receives the intermediate list. At 54961–54969 the
conversion through 3D5D0 follows +0 links to the sentinel at [R14+8]
and reads typed values at +10. At 3D68B and 3D69E a tuple tag at +8
becomes a descriptor tag at +10. Check type resolution at 3D699.
String lookup at 3D703–3D727 uses the low 21 bits and 32-byte entries.
The copy at 3D733 precedes linking at 3D767.

For `ck:205, 212–213` follow the linked descriptors. At the pre-call
site the intermediate at R14 pointed to Osiris+77EE8 with head R14+20.
The Vulkan list had tags 11, 6, 5. On DX11 the first link jumped to
RDX+40 and the next left the captured range. At 543D1 the method saves
the head. Check the suffix at 75BE8, kind at 544D6, conversion at 544FA
through 3CB50 and lookup through 91540. The dword saved at 54456 is
compared at 54550 and restored at 5455A. AL is read at 5497B. Confirm
dialog events separately.

### Dialog signatures

Check these handles and ordered argument tags in the active mapping.
The two Volo resources in `ck:187` are
`f754e023-af3e-9ee6-d345-f7f88e7be0c8` and
`ba7c506d-c743-5dc9-7d98-eeea7b4ef2a2`.

| Operation | Handle | Tags |
| --- | --- | --- |
| SpeakerGetDialog | 8000277A | 5, 1, 11, 1 |
| DialogIsAutomated | 80002782 | 11, 1 |
| DialogSpeakerHasLines | 8000278A | 11, 1, 1 |
| GetHasDefaultDialog | 80002832 | 6, 1 |
| GetDefaultDialog | 8000283A | 6, 11 |
| DialogStartRequested | 80000FAB | 5, 5 |
| DialogStarted | 80000F4B | 11, 1 |
| DialogEnded | 80000F7B | 11, 1 |
| GetFlag | 80000F1A | 16, 5, 1 |
| GetFlagName | 80000F3A | 16, 4 |

## UI identity and text

At `ck:203–204` verify the signed recursion count at RBX +0C and
pointer-sized thread ID at +10 on every call. The instrumented return
starts with `90 48 8b cb ff 15`. Use the original image for call bytes.
For `ck:214–243` match the selected actor's salted handle and dialog
instance to the story speakers. ContinueAnswer can point to the sole
enabled entry during speech with ShowAnswers false. In Russian,
BodyText for Volo nodes `b960876e` and `bb90f8f8` had 97 and 11 UTF-8
bytes. For the Nautiloid nursery include italic tags but exclude numbering
and the separately rendered Investigation prefix.

In Game.pak (`2c26183717b4511dadc00e07906932720b4f813c6a412fb4ea408cb02a08ec11`),
`CharacterSheetTemplates_k.xaml` passes level and class at line 3186,
level and race at 4289 to `hd678d4eeg181fg499dg9e81g2146ab24e03a`.
`SaveLoad.xaml` line 493 and `SaveLoad_c.xaml` line 224 pass caption
`hbbc4fb50ga17ag467dgb3b8g8db652071022` then version to
`hf5795482g056ag446fgb664gfe2b0007058e`. Inspect the actual widget
independently of the translated template.

## UI and input on Steam 25605617

The DX11 and Vulkan PE headers start at decimal offsets 528 and 496.
Check `ck:244–253` for root and dispatch sites. Both images contain 82
direct references to the 21-byte `Noesis::Visual::GetView` accessor,
including GetKeyboard, GetMouse, CaptureMouse and ReleaseMouseCapture.
The same visual returned the same non-null view to GetMouse and GetKeyboard
on `WT/High/WT_0`. The splash Panel caches `IsEnabled` in bit 14 at +118.

| Site | DX11 RVA | Vulkan RVA |
| --- | --- | --- |
| SDL poll return for keys, mouse and axis | 57AB6A | 57B82A |
| SDL poll return for controller buttons | 57B562 | 57C232 |
| Controller target | 57DC00 | 57E8D0 |
| Return from controller target | 57ABAC | 57B86C |
| Outer indirect call return shared by the three devices | 3DF8E51 | 3DF800F |

The poll returns include native Windows D3D11. The DX11 controller
stacks used DXVK 3.2. The prefilter subtracts 603, bounds the result
to 52 and maps 650–652 to cases 2–4 before later dispatch. Stock
SDL2.dll exports SDL_PushEvent at 1C160 and SDL_JoystickAttachVirtual
at 1B860 but reports no virtual joystick support. The upstream 2.30.6
DLL `2cc8f55e614a24eb3b42413668d82f34526d8b2aa3682f075a975d94ed7a55ad`
supports virtual attachment and detach with the same 845 named exports and ordinals.

In `Patch8_HotFix9.pak`, keyboard ModBrowser.xaml invokes
`UpdateSearchCommand` with True on refresh. Lib_Keyboard.xaml passes
the selected mod to `ToggleModEnabledStateCommand`. A PAK added at
the main menu on DX11 can remain absent from Installed after refresh.
On both images a copied save missed by the open Load Game list became
available after restart. Check actual discovery before selection.

The renderer windows exposed no direct MSAA children. For input mode,
inspect `ComboItems`, `SelectedItem` and `Enabled` on the stock Gameplay
option. A visible `Data.UIInputMethod` binding does not establish a
writable property. On the controller splash page `UIAccept` plays
`CloseSplashAnim`. Its completion trigger sends `OpenMainMenu`.

## Serialized behaviour on Steam 25605617

In Basic_Level_A, `AnubisConfigName` is a FixedString. The placed
character's MapKey identifies the Creator. Join its Entity to
Component.Handle, then follow TreeIndex, initialized state and variable
range. Scalar indices differ across renderers. A Boolean set before
the animation only confirms entry. The stock `CAMP_Companion.ann` uses
`CUST_Drinking_01_Drink_Wine_Glass_A_3f6ab5b5-6c83-456d-932e-23a260378b6b`.
In Patch8_HotFix10.pak the GustavX story
`3f42e8f9d5811163a2b3423c2cfd123f47dbd6736df85159563090a5e45c0839`
has one `MOO_WallTentacle_OublietteArrived` consumer in
`Act2_MOO_WallTentacle`. It plays an effect on the target. Check parent
goal activation independently.

## Toolkit 19988805

Match the catalog DLL identities and the following editor images.

| Image | SHA-256 |
| --- | --- |
| Glasses.exe | `2e4fe7debf1f5e8dd275c49d4824c3fcb51ce270b8149012b1fc6be1b782a26e` |
| StoryPlugin.dll | `22aa85620a03df45d2c0dff6ab62ddd714ba15436e26a4a4644aa800bacbed71` |
| OsirisBinding.dll | `85799621cd99bb9fe8b0e5e53923a97c3c1a6a709edd3f0da2526b89b634b3b6` |

Glasses enters at 9C1DE through `mscoree.dll!_CorExeMain`, CLR token
06000001. StoryPlugin imports `ls::ModManager::GetActiveMod` and
`GetLoadOrderedModules`. EoCPlugin imports `osi::OsirisManager::CompileStory`
from OsirisBinding. It takes two engine string references and returns
false for a missing member at [RCX+10] at 3C6A.

`StoryEditor::OnReloadStoryClicked` calls the backend at IL_0005.
`OnReloadStory` marshals to the main thread, checks `m_OsirisManager`
and calls ReloadStory at IL_0046. `MEoCOsirisManager::ReloadStory`
claims server tickets at IL_0021, obtains `esv.StoryImplementation` at
IL_0026 and discards the Boolean returned by the call at IL_002C.
This selects the editor session only.

`EocClient::CommandSetInputMode` accepts one string. `auto` sets policy,
`keyboard` requests SetKeyboardMode(true) and `controller` requests
device enum 3. The controller setter checks `AreInputTypeModeChangesBlocked`
before passing the enum and true to `ls::InputManager`. The manager maps
the all-ones sentinel to 3 and calls SetPlayerDevice for player zero.
`ecl::InputController::SetControllerMode` takes a Boolean.
These signatures establish neither connected hardware nor retail support.

In NoesisGameUI.dll, `gui::ViewModelProvider::CreateComboItem` takes
`__int64` and two `TranslatedString const&` arguments and returns a Noesis
pointer to `gui::VMEnumData`. The integer alone cannot identify a saved
ordinal. The `Noesis::GUI::DisableInspector()` export in the Toolkit
does not establish an active Inspector in retail.

## macOS symbol identities

For demangled table SHA-256
`91b6c4c56bc02014f521e32b15d16c7bc0e1f1d3a7d398596047642f8fcb2fe1`,
`gui::DCWidget::OpenLoadGameDialogCommand` has key `00000001024BE9C8`.
`gui::VMGameData::GetUIInputMethod() const` is distinct from
`gui::VMComboBoxSetting::SetFromUISelectedItem(gui::VMEnumData*)`.
The table also names `DCSavegames::DoInit`, `DCModBrowser::ToggleModEnabled`,
`ModManager::RefreshAvailableMods` and the XamlProvider operations
LoadXaml, PreloadXaml and ClearPreloadCache. No Windows ABI follows.
