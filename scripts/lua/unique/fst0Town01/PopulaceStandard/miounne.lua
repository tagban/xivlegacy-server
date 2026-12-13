require ("global")
require ("trl0start")

-- Getting Started (#665): the guild counters guide; see trl0start.lua.
function onEventStarted(player, npc)
	trl0StartTalk(player, npc);
end
