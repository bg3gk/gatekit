# Installation and profile contracts

Follow the [Manager guide](../crates/game/player.md) for user actions.
These are the design and acceptance requirements for the launch path in
the [architecture](architecture.md).

## Manager and profiles

Desktop and CLI use the same Manager operations. Preview resolves changes on a copy.
The launch worker retains session leases after either UI closes. Manager runs in
any supported writable folder, including one inside the game installation.

### What belongs to a profile

Manager maps names, IDs and paths to verified directories and stores shared UI layout.
The profile owns all mutable state, including private home, saves, settings, mods,
load order, staging, receipts, captures, incidents and research. An offline volume
makes its profiles unavailable.

Use physical local NTFS paths. Keep permissions and drive mappings intact. Verify
copies before moving, preserve identity on moves and assign a new ID to clones.
Check writers, links and allocated space including caches before cleanup.

The selected installation is the default for new profiles. Each existing
workspace records its own source. Reading that record and checking ownership
of its private home must work with the source offline. Only an explicit
[relink](../crates/game/player.md#after-moving-bg3) can change it. Under both
leases, stage the private projection on the profile volume, journal the swap
and publish the workspace record last. Until recovery completes, keep the
profile visible and block play. Recheck the installation across the launch
handoff and verify the actual binaries and archives before use.

Refresh keeps the recorded source and always rebuilds a prepared shared-media
view. It uses the same journal as relink. Match directory identities as well
as file inventories across renames, including when both installation records
are unchanged. Resume local publication before checking the source again.
Only relink can resume a change to another game folder.

BG3 can write before the first SDL callback. Isolate home and game view before
launch. Share only verified immutable media and resolve archives consistently
in BG3 and the media runtime.

### Packages and deployment

[Projects](../sdk/PROJECTS.md#author-projects) keep package identity, dependencies,
resource mappings and build settings in `gatekit.toml`. Keep personal profile
names and saves out of shared projects. Cargo owns Rust versions and dependencies.
Resolve the pinned SDK from a GitHub release or verified local archive. Generate
manifests and module metadata while retaining imported extensions and IDs.

One project
can produce a standalone PAK for content supported by BG3 alone and a single
GKM containing all static GateKit content, including any DLL. Preserve
module UUIDs and native resource keys across alternative builds. Check
capabilities and save dependencies before substitution. A shared UUID alone
does not establish compatibility.

Discover new GKM files in the selected profile's ordinary BG3 `Mods` folder.
Manual installation selects a new package automatically, subject to validation.
Keep explicit disablement and queue position by ID across updates and file
renames. Report duplicate providers for selection. Leave user files intact.
Read ready resources directly from the installed package where supported.
Extract libraries and only those other files whose consumers require it.
Account for derived data separately. Keep each backing file while a reader,
mapping or consumer can still use it.

1. Inspect manifests, content and generated imports without executing package code. Validate stable package IDs, duplicate owners, architecture, ABI, image support, dependency cycles, path traversal, case collisions, redirects and archive integrity. Installing or enabling expresses intent. No extra trust ceremony.
2. Resolve only required capabilities and active options. An engine adapter names the builds it supports. A consumer of a portable operation need not know the executable. Resolve hard edges before hints, break ties deterministically and retain disabled selections.
3. Preview missing or ambiguous operations, reverse dependencies and affected behavior. Report which feature remains available. A live probe can still fail after a successful preview. Use the [same dependency graph](../crates/manager/src/packages/compatibility.rs) for an installed or hypothetical selection.
4. Assemble ordinary PAKs, projects, loose assets and GateKit packages in [content order](runtime.md#prepare-content). Give each destination one materialized owner. Verify the expected revision, stage on the destination volume, journal replacements and publish receipts atomically.
5. Recover an interrupted transaction under an exclusive lease. After package receipt removal, finish selection, order and source cleanup against the verified workspace and private home even if the old game is offline. Preserve unrelated edits. Readers cannot recover pending writes. Apply the same inventory-last rule to Manager updates. Keep optional Tools independently replaceable.

### Launch and lifetime

Acquire the workspace lease before the view lease. Prepare the selected renderer, store and private view. Tie the process handle, creation time and image to this session. Distinguish Manager's media-only launch, empty Host, active mods and a clean control.

Separate image identity from adapter support. A structurally valid alternate renderer or SDL can attempt a media-only launch after a crash warning. Keep the actual image digest and an unknown build in the receipt. Verify private copies, supporting libraries, archive content and process identity independently. Resolve media imports against the selected image. Require a verified SDL for window hooks and an exact build match for engine offsets and Host. Never omit a selected package implicitly.

Track startup, renderer readiness and world entry independently. For a direct save verify slot, level and running client/server pair. A lock or a launch marker alone cannot prove the game is alive. Reconcile stale markers after a crash or reboot. A [startup receipt](../crates/game/src/profiles/activation.rs) covers the identified activation only.

Preserve unsaved work if Manager closes. Stop or recover only the matching process. Retain leases until the last writer exits. Test two profiles in both launch orders, both renderers, simultaneous writes to one profile, interrupted deployment, a missing drive and a game surviving UI failure. Verify transient filesystem and registry activity, ports, overlay, cloud and achievements independently.

Interactive visibility follows the current renderer window and native dialogs. Park the window before its first show and preserve the original placement through repeated visibility changes. Let Windows handle foreground transfer when its active window hides. Never activate another application to repair an earlier focus loss. Validate Explorer registration as well as placement, input recipients and capture on both sides of a switch. A separate non-input desktop also isolates native windows outside the SDL adapter's lifetime and threads.

### Persistence and authority

| Lifetime | Key and behavior |
| --- | --- |
| UI or session | Activation and surface generation. Expire actions on replacement. |
| Profile | Package ID and explicit user choices. Keep unknown owners' data intact. |
| Campaign and character | Verified campaign and actor identity. Preferences can follow an actor to an earlier save. |
| Save revision | Exact successful engine transaction, slot and archive revision. A newer save in the same campaign cannot substitute. |
| Guest | Independent local state under confirmed identity. Stay temporary when authority or identity is uncertain. |

**Storage** exposes three persistent scopes through one interface.

See the [storage layout](physical-formats.md#storage) and
[save boundary](../crates/host/STORAGE.md) for activation snapshots,
per-owner frames and publication checks. A retained record does not
prove activation. Slot names and game IDs can survive overwrites.

Profile holds local defaults. Campaign uses a verified GameSessionID
across branches. Moving one LSV transfers Save records alone. Manager,
Tools and mods may read all owners in the selected context. Public records
offer a contract, internal ones may change. Expose unknown schemas as
metadata and bytes. Only the owner writes via the SDK. Other mods use
the owner's exported operations. Host preserves unknown records even with
no active mods. Exercise cancellation, branch copies, deletion, reset,
reconnect and interrupted publication.

Report module differences, observed resource references, world and Story
state, and stored records separately. Show uncertainty. Warn that saving
without Host can discard GateKit data and that restoring packages may
leave lost objects unrecovered. Offer backup and a preview of restoration
in the current or a new isolated profile. Preserve personal data and let
the player attempt to continue where BG3 permits.

Never infer multiplayer authority from a local player count. Verify side, replication, campaign and effective simulation packages before accepting shared effects. Revalidate on dispatch and authority change. Deduplicate retries only within a known session window. Keep unsupported simulation unavailable and independent cosmetic behavior usable.

## GateKit Network Service

Offer one optional elevated setup at installation or first use of Manager.
The installed GateKit Network Service manages GateKit network rules for all
current and future profiles. Manager, CLI, BG3 and mods run without
elevation. Offline use requires no service. Ordinary profile operations,
including rule repair, relocation and removal, require no further UAC
prompts. Explicit service maintenance and removal may require elevation.

Support native BG3 Internet multiplayer as well as LAN. Preserve online
lobby creation and discovery, hosting, joining, invitations, direct
connection and reconnect through the supported game and store routes.
Keep the service out of account sign-in, matchmaking and game traffic.
Verify each route against the same stock game and store configuration.
Report unavailable account, platform and cross-play combinations separately.

Keep networking off by default and store each profile's choice independently
of firewall state. Authenticate the caller and verify authority over the
profile and both game images. Keep the service executable protected from
unprivileged replacement. Accept only narrowly defined operations for
verified GateKit profiles. Derive both exact executable paths internally.
Keep LAN inbound UDP limited to Private networks and LocalSubnet. Determine
Internet capabilities separately from verified game and store requirements.
Use only the access required by the selected mode. Do not widen LAN rules
to all remote addresses or disable profile isolation.
Never accept arbitrary programs, commands or firewall policies. Preserve
unrelated rules and remove owned rules on retirement. Keep profile data
inside the profile. The service owns only its system integration.

Launch enables network capabilities only after verifying the requested
profile's applicable policy for the selected renderer and mode. Missing or
inconsistent authorization leaves the renderer offline with diagnostics.
Network access grants no additional storage authority.
