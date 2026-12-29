# Test and replace packages

[Developer sessions](DEVELOPER.md) · [Connect](DEVELOPER.md#connect-to-the-game) · [Live help](DEVELOPER.md#inapi-catalog)

## Run a package experiment

In a running local world, discover a native provider subscribed to
`RESEARCH`. Discovery does not invoke the provider. Substitute its ID
and consult its protocol for positive 32-bit action selectors.

~~~jsonl
{"op":"call","name":"run","args":["example/probe"]}
{"op":"results"}
~~~

1. Verify `session`, `package`, `revision` (package SHA-256), `generation` and
   Host `world`. Only an explicit command can dispatch an action. Call `run`
   with the complete returned object and the numeric selector. The inspector
   validates all arguments and permits one outstanding experiment or reload.
2. Match the queue ticket to the `run` record. The event thread rechecks the
   target, client and server. Saving, changing worlds, replacing the revision
   or withdrawing the subscription can prevent delivery.
3. `delivered = true` means the single callback returned. Verify acceptance,
   completion and restoration with the provider. Host never retries. Inspect
   the session after a lost reply before issuing another command.

### Compare two published views

Choose distinct items that appear in both views. Record the session,
epoch, world and equipment generation before reading either view.
Compare source IDs and order only for complete publications from the
same owner. Recheck the session and generations before marking the
result in the inspector. A snapshot describes the published frame and
cannot establish whether a preview is still open.

## Reload in the running profile

Use the connected tool's `staging.code` or `staging.catalog` path. Place an
unpacked, complete package below the corresponding directory, for example
`example/rule/manifest.toml`. Keep the installed package intact.
Publish a finished tree before issuing the command.

~~~jsonl
{"op":"action","name":"reload","args":["example/rule"]}
{"op":"action","name":"reloadCatalog","args":["example/rule"]}
~~~

Send one action at a time. For `result.event = action` match
`result.receipt.details.ticket` to the initial reply. Check `committed`
and the revision or error under `details`. An ordinary `call` requires
reading event history. The action receipt survives eviction from `results`
while connected. Disconnect drops the notice and preserves publication.
Verify the active revision if the outcome is unknown.

The inspector thread verifies the package and builds the catalog. Host
publishes at an SDL boundary. World entry, exit or a catalog change during
preparation invalidates the candidate. Recheck world and revision before
restaging. With no arguments `reload` prepares active staged Wasm guests
and data patches together.

| Wasm replacement | What to check |
| --- | --- |
| [Provider](../../sdk/examples/reputation/README.md) | Preserve every schema, signedness, policy and event-query link. Rejection preserves tokens, state and readers. Save receipts before success clears state and receipts. Rediscover tokens and reopen readers. |
| [Caller](../../sdk/examples/courier/lib.rs) | Provider receipts survive. |
| [Listener](../../sdk/examples/reputation/README.md#follow-from-wasm) | Check the start ticket, then query package status for later deliveries. Replacement retires pending waits. Rejection preserves the active generation and stream positions. |
| [Transform participant](../../sdk/examples/bonus/lib.rs) | Keep the callback and schema. Disable registration to withdraw. The next action uses the new set. |

If a call traps, returns a malformed response or fails to publish a staged
fact, the group disappears from help and existing readers end. Check the
provider's `plugin.log`. Reload a corrected package to start a new group.
Other isolated handlers keep running.

For a data patch put one complete GKM in
`staging.code/<package-id>/`. Keep its manifest, variant, dependencies,
schema and file inventory unchanged. Only non-native record operations
can change. A stale player choice or a changed input to a generator
requires a fresh resolution before launch.

Subscribers must collectively read all changed record sets and each must
acknowledge the prepare event for that attempt. If a check fails before publication,
Host aborts the proposal and retains the active group. After publication,
a missing commit acknowledgement leaves the consumer result unknown.
Check the revision in the error before retrying. Verify the effect in the
world separately. Replacing a whole native plugin, physical assets,
native game records, schemas or contracts requires a restart.

### Replace a native responder

Declare exactly one replaceable handler in the installed package using
`client.respond(import, gatekit_sdk::replaceable_handler!(lamp, adjust))`.
Build a separate Rust cdylib using `gatekit_sdk::native_responder!(lamp, adjust)`.
The function must be synchronous and pure. It cannot own tasks, engine
registrations, GPU objects or persistent state. The installed plugin keeps
its subscriptions and owns all resources. Native code runs with the game's
privileges. A matching descriptor cannot establish safety.

Put the finished DLL at `staging.code/<package-id>/<lowercase-sha256>.dll`.
Call `reloadResponder` with the package ID and the 64 hexadecimal digits.
Use `installed` as the second argument to restore the original function.
Check the ticket's `reload` result for the image, target and committed
revision. A change advances both the package generation and service revision.
Reapplying the active image preserves both. Host checks
the digest, sole entry point, ABI, operation, phase and both complete wire
layouts before loading. Publication fails if a call is still executing or
the session changed. Inspect the outcome before issuing another command.

The process retains each distinct loaded responder DLL until exit. The
result reports `retained_images` and `mapped_image_bytes` when available.
The latter sums PE image sizes, excluding dependencies and private heap
allocations. Limits are 32 MiB per file, 32 loaded images and 128 MiB
of mapped images per process. Reusing a digest reuses the image. Restart
before loading another distinct image past either session limit.

For an offline check, run `cargo run --locked --offline --example verify`
in the [transform fixture](fixtures/transform/Cargo.toml). It builds a native provider
and Wasm guests, then tests batch handling, isolation and recovery.

In a running profile, subscribe with `:on fit obs` before switching
responders. Match the committed revision, contributor, generation and
response digest to a fit event. Try an incompatible candidate, reapply
the active digest and verify the revision stayed fixed. Restore
`installed` and verify the observed effect separately.

### Replace a translation catalog

`reloadCatalog` replaces the translations and their private Wasm formatters
together. Match the staging manifest to the installed package. A new module
restores retired formatters for that package. Other packages keep their
previously published edits and formatter instances. Host delivers
`CATALOG_CHANGED` on commit.
Failed or stale replacements leave the active catalog and revision intact.
This updates Host message queries. Rebuild the game localization archives
and restart to change already mounted native strings.

### Verify a visibility conflict

Use a test profile with a visibility provider and a rule that initially
agrees with it. Start with a visible stowed bow and no saved choice.
Record its identity and view in the [equipment inspector](../desktop/README.md#equipment-decisions).

Stage a variant that hides the bow. Reload the rule and check the
committed revision. Find the new `RangedMainHand` disagreement for the
same item. Preview the rule and verify the bow remains visible. Apply
the choice and wait for an observation with
reason `Player` and observed visibility false. Compare the frame, then
reset using the new receipt. Check for a fresh disagreement, observed
visibility true and a visible bow. An empty `applied` field gives no
evidence of a write in that generation.

Restore the original Wasm file in staging and reload it. Check the commit
and renewed agreement in the same world.

Repeat on DX11 and Vulkan. Keep the actor and item fixed through each
sequence. If the game replaces the displayed model, select the new
instance before comparing its state. Check that reset removed the saved
choice and left unrelated rules intact.
