//! The world observer stays suspended until world retirement.
use gatekit_sdk::inapi::guest::{SessionGame, WorldGame, emit};

gatekit_sdk::session_task!(startup);
gatekit_sdk::world_task!(observe);

async fn startup(_: SessionGame) -> Result<(), String> {
    emit("started");
    Ok(())
}

async fn observe(game: WorldGame) -> Result<(), String> {
    let input = game.input();
    let watch = input.watch().await?;
    loop {
        let state = input.next(watch).await?;
        #[cfg(slow)]
        {
            let mut hash = state.revision;
            for _ in 0..10_000 {
                hash = std::hint::black_box(hash.wrapping_mul(31).wrapping_add(1));
            }
            std::hint::black_box(hash);
        }
        emit(&state.revision.to_string());
        #[cfg(trap)]
        core::arch::wasm32::unreachable();
    }
}
