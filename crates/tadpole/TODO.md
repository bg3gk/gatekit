# Tadpole TODO

- [ ] Report confirmed hardware watch coverage per thread. Mark results partial after coverage loss.
- [ ] Address missed hits during cold starts. Check both checkpoints on the Rust fixture during a cold start, on an initialized thread, as the thread set changes and during cancellation. Verify that the action ran and the state was restored after detaching.
- [ ] Improve Stalker shutdown on a sleeping thread. Check final event delivery, collection shutdown, script unloading and detachment separately. Record losses and timeouts. Verify normal shutdown and reattachment on the same Rust fixture.
- [ ] Automate control and action replays. Record readiness, window boundaries, independent evidence of the effect and the cleanup outcome. Check that both observations cover the same scope.
- [ ] Add image-specific descriptions of engine types, fields, events and object generations. Test them against positive and negative examples.
- [ ] Observe values before access and verify object lifetimes. Test owner relocation and reallocation at the same address.
- [ ] Check trace completeness when multiple threads run concurrently.
- [ ] Test code patch application and rollback in a dedicated BG3 test instance.
