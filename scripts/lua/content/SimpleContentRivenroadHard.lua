require ("global")
require ("modifiers")
require ("dungeon")

-- A copy of Rivenroad (zone 257, dungeon.lua "rivenroad_hard") for
-- The Raven, Nevermore (Sum6w0): Nael van Darnus, fought again. His fall
-- empties the content roster, which fires "battleComplete" to the director
-- (InstanceRaidNormalWhiteGeneral).

NAEL_VAN_DARNUS = 1933;

function onCreate(player, contentArea, director)
	startRaidClock(contentArea, "rivenroad_hard");	-- the duty timer (#710)
	director:AddMember(player);
	local nael = GetWorldManager().SpawnBattleNpcById(NAEL_VAN_DARNUS, contentArea);
	director:AddMember(nael);
	-- The player can't die in content yet (no death/return flow there).
	player:SetMod(modifiersGlobal.MinimumHpLock, 1);
end

function onZoneIn(player, contentArea, director)
end

function onUpdate(tick, area)
	checkRaidClock(area);
end

function onAbort(player, contentArea, director)
	player:SetMod(modifiersGlobal.MinimumHpLock, 0);
end

function onDestroy()
end
