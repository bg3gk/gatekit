# Storage Counts

This SDK example logs three counters under the package ID
`example/storage-counts`. All use the key `counter` and eight little-endian
bytes. The inputs are the supplied Rust crate, its gatekit.toml and the
SDK. No external assets or game modifications are required.

Build from this directory with the SDK and Manager.

~~~text
cargo test --locked --offline
gatekit package --target gkm
~~~

Install the resulting GKM in an isolated profile. Use Host and a save
with a verified GameSessionID. Start with no records from this example.

| Scope | Visibility | Update |
| --- | --- | --- |
| Profile | Internal | Each verified world entry in the profile |
| Campaign | Public | Each entry in this profile with the same GameSessionID |
| Save | Public | Each confirmed save along the current branch |

The log reports the committed value before each edit. Profile and Campaign
writes return tickets. A queued value can still fail. Save writes are
staged in BEFORE_SAVE and the new count is read after a successful
AFTER_SAVE. An absent counter starts at zero. A malformed payload,
unavailable context or incompatible schema is left untouched.

1. Enter a world and make two saves A and B in different slots. Save counts
   are 1 and 2. A cancelled save does not advance the count.
2. Load A, then B. The Save count follows each archive. The two personal
   counters continue across both loads when their publications succeed.
3. Enter a second campaign. Its Campaign counter starts at zero. Return
   to A and check the first campaign's count.
4. Transfer just A to a fresh profile. Its Save count is 1. Both personal
   counts start at zero, even for the same GameSessionID.

With the game stopped, inspect the selected profile with
`gatekit saves storage profile`, `gatekit saves storage campaign --slot A`
and `gatekit saves storage save --slot A`. Substitute the actual slot
folder for A. Add `--owner example/storage-counts --key counter` to read
the exact bytes. Internal records are readable but their schema is private
to the owner and may change.
