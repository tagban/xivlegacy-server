require ("global")
require ("questbattle")

-- Eye of the Dragon (Drg0j1): the fell creatures near Camp Nine Ivies.
-- When every foe is down the content has no hostiles left, which fires
-- "battleComplete" to the director (jobQuest.runFightDirector).

-- One wolf: two level 30 foes are too much for a lone Lancer 30, the
-- quest's gate (#764). Spawn 3751 is left unused.
local BNPCS = { 3750 };
local FIGHT_LIMIT_SECONDS = 480;
-- Where a loss sets the player down (outside the trigger circle).
local SPOT = { 151, 1680.0, 26.6, -900.0, 1.6 };

function onCreate(player, contentArea, director)
	questBattle.create(player, contentArea, director, BNPCS);
end

function onZoneIn(player, contentArea, director)
	player:ChangeMusic(37); -- the 1.x duty theme
end

function onUpdate(tick, area)
	questBattle.update(tick, area, FIGHT_LIMIT_SECONDS, function(player, timedOut)
		questBattle.leave(player, SPOT);
	end);
end

function onAbort(player, contentArea, director)
	questBattle.abort(player);
end

function onDestroy()
end
