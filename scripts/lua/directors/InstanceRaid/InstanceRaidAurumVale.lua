require ("global")

-- The client's own director for this dungeon (dungeon.lua).

function init()
	return "/Director/InstanceRaid/InstanceRaidAurumVale";
end

-- The entry notice. The client's raid director takes the copy's Now Loading
-- fade-in from reloginEvent (or startEvent); without it the fade's lock on
-- the player stays set, and the client then runs no command at all: Return
-- on the boss chest or any other NPC does nothing. reloginEvent(contentId,
-- startTime, finishTime, eventType, clearFlag): no start time means no
-- countdown, and clearFlag true leaves the timer widget closed (this server
-- sends no time limit). The content id is the copy's raid list entry: the
-- director's clearEvent on the way out names it in its notice
-- (worldMaster 52021), and with 0 the text never expands (#679).
CONTENT_ID		= 6;		-- the Aurum Vale in the client's raid list (dungeon.lua OPEN_RAIDS)

function onEventStarted(player, actor, triggerName)
	callClientFunction(player, "reloginEvent", CONTENT_ID, 0, 0, 0, true);
	player:EndEvent();
end

function main()
end
