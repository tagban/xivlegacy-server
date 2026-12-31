//! Unique items (`isRare`) handed out by the server itself: monster drops,
//! dungeon chests and regional leve rewards (#941). A player can hold one
//! of a Unique item, as Lua `AddItem` already enforces for scripts (#931).
//!
//! What happens instead is our choice; no archived 1.0 page was found
//! that says what the game did:
//! - a drop of a Unique item a player already holds is skipped for them,
//!   with the shop's line 40279 ("You cannot have more than one ... in
//!   your possession at any given time.");
//! - a chest whose only item the opener already holds stays closed for
//!   them (40279); another player of the copy can open it. In a chest
//!   with several items, each item goes to a random player who doesn't
//!   hold it, and is left out (40279 to the opener) when everyone does;
//! - a leve hand-in skips a held Unique reward item (40279) and pays the
//!   rest (gil, seals).
//!
//! GM tools are unchanged.

use crate::database::Database;
use crate::runtime::actor_registry::ActorRegistry;
use crate::world_manager::WorldManager;

/// "You cannot have more than one <item> in your possession at any given
/// time." (the shops' line).
pub const MSG_ONLY_ONE: u32 = 40279;
const LOG_SYSTEM: u8 = 0x20;

/// Whether `player` must not be given `item_id` because it's a Unique item
/// they already hold. A database error counts as held (the item isn't
/// given), so a failed read never makes a second copy.
pub async fn held(db: &Database, player: u32, item_id: u32) -> bool {
    match db.unique_already_held(player, item_id).await {
        Ok(v) => v,
        Err(e) => {
            tracing::warn!(player, item_id, err = %e, "Unique check failed; item not given");
            true
        }
    }
}

/// Tell `player` they can't have a second `item_id` (40279).
pub async fn tell_only_one(
    player: u32,
    item_id: u32,
    registry: &ActorRegistry,
    world: Option<&WorldManager>,
) {
    let Some(world) = world else {
        return;
    };
    crate::runtime::quest_apply::apply_send_game_message(
        player,
        crate::packets::send::misc::WORLD_MASTER_ACTOR_ID,
        MSG_ONLY_ONE,
        LOG_SYSTEM,
        &[i64::from(item_id), 1],
        registry,
        world,
    )
    .await;
}

/// [`held`], and if so tell the player (40279). Returns whether the item
/// must be skipped for them.
pub async fn skip_for(
    db: &Database,
    player: u32,
    item_id: u32,
    registry: &ActorRegistry,
    world: Option<&WorldManager>,
) -> bool {
    if !held(db, player, item_id).await {
        return false;
    }
    tracing::info!(player, item_id, "Unique item already held; skipped");
    tell_only_one(player, item_id, registry, world).await;
    true
}
