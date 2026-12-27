--[[

TeleportCommand Script

Functions:

eventRegion(numAnima)
eventAetheryte(region, animaCost1, animaCost2, animaCost3, animaCost4, animaCost5, animaCost6)
eventConfirm(isReturn, isInBattle, cityReturnNum, 138821, forceAskReturnOnly)

Anima (map-server/src/runtime/anima.rs): 1 back every 4 hours, up to 100.
Another region costs 6, the current region 4, a city's aetheryte plaza
half (3 or 2). Return is free, and so are the camps the client's menu
shows as free (IsTeleportFree in aetheryte.lua: five camps always, the five
Atomos camps while the Atomos event runs). Favored
destinations (also half price) are not built in this server yet. Game messages (worldmaster sheet,
client data/03/A2/00/BC.DAT):
  34101 "Teleporting to <aetheryte>... Anima cost: <cost> of <held>"
        params: kind (1 logging out, 2 returning, 3 teleporting), aetheryte id, cost, held
  34115 "You do not have enough anima. (<p2> of <p1>)"
        sent as (cost, held) so it reads "(held of cost)", e.g. "(0 of 4)".
        (34114 is "No.": rows 34107-34132 follow 34101-34105 in the sheet)

--]]

require ("global")
require ("aetheryte")
require ("utils")
require ("dungeon")

teleportMenuToAetheryte = {
	[1] = {
		[1] = 1280001,
		[2] = 1280002,
		[3] = 1280003,
		[4] = 1280004,
		[5] = 1280005,
		[6] = 1280006
	},
	[2] = {
		[1] = 1280092,
		[2] = 1280093,
		[3] = 1280094,
		[4] = 1280095,
		[5] = 1280096
	},
	[3] = {
		[1] = 1280061,
		[2] = 1280062,
		[3] = 1280063,
		[4] = 1280064,
		[5] = 1280065,
		[6] = 1280066
	},
	[4] = {
		[1] = 1280031,
		[2] = 1280032,
		[3] = 1280033,
		[4] = 1280034,
		[5] = 1280035,
		[6] = 1280036
	},
	[5] = {
		[1] = 1280121,
		[2] = 1280122		
	}
}

-- Round 5 (Garlemald-Server #46): the round-2 belt-and-braces
-- stageAfterQuestWarpDirector kick is gone. Wire-proven: the wipe +
-- 0x00E2(0x10) warp recipe completes on its own — warp-END (RX 0x0007)
-- arrives independent of any kick — so the veil never needed the
-- noticeEvent round-trip. Worse, the client orders desktopWidgetMode(16)
-- on EVERY event begin (_onPreEvent) and only _onPostEvent cancels it — a
-- kick whose EndEvent lands mid-reload loses that teardown and leaves the
-- session-global desktopWidget masked (the "tutorial mode" menu lock).
-- pmeteor stages the director at exactly ONE site (man0l1.lua's Baderon
-- SEQ_000→SEQ_003 beat — see its round-5 note above onStart). The
-- EndEvent-before-warp ordering below (round 1) is unchanged.

function onEventStarted(player, actor, triggerName, isTeleport)

	local worldMaster = GetWorldMaster();

	if (isTeleport == 0) then		
		while (true) do
			regionChoice = callClientFunction(player, "delegateCommand", actor, "eventRegion", player:GetAnima());
			
			if (regionChoice == nil) then break	end
		
			while (true) do
				-- Each destination's cost from where the player stands (0
				-- for a slot the region doesn't have).
				local costs = {0, 0, 0, 0, 0, 0};
				for slot, aetheryteId in pairs(teleportMenuToAetheryte[regionChoice] or {}) do
					costs[slot] = player:GetTeleportAnimaCost(aetheryteId);
				end
				aetheryteChoice = callClientFunction(player, "delegateCommand", actor, "eventAetheryte", regionChoice, costs[1], costs[2], costs[3], costs[4], costs[5], costs[6]);
				
				if (aetheryteChoice == nil) then break end

				local destAetheryteId = teleportMenuToAetheryte[regionChoice][aetheryteChoice];
				-- Server-authoritative attunement gate (Garlemald-Server
				-- #46, round 5): the client's region menu lists every
				-- aetheryte regardless of attunement, so an untouched
				-- destination must be refused HERE. Attunement is granted
				-- on first touch (AetheryteParent.lua onEventStarted →
				-- UnlockAetheryteNode, persisted in characters_aetherytes,
				-- seed 068). No world-master sheet id for the retail "You
				-- are not attuned" line survives in the local dumps, so
				-- send the plain-text refusal (same SendMessage mechanism
				-- as AetheryteParent.lua's leve-error line) and loop back
				-- to the aetheryte list. Return/inn/homepoint branches
				-- below stay ungated.
				local animaCost = player:GetTeleportAnimaCost(destAetheryteId);
				if (IsTeleportFree(destAetheryteId)) then
					-- shown as free in the client's menu (aetheryte.lua):
					-- the [dev1486] camps, and the Atomos camps while the
					-- Atomos event runs
					animaCost = 0;
				end
				local anima = player:GetAnima();
				-- Anima off ([anima] enabled = false in map.toml): free, and
				-- 34101 leaves out its cost line for 0. The menu above keeps
				-- the prices, since the client hides a destination costing 0.
				if (player:IsAnimaEnabled() == false) then
					animaCost = 0;
				end
				if (player:HasAetheryteNodeUnlocked(destAetheryteId) == false) then
					player:SendMessage(0x20, "", "You are not attuned to that aetheryte.");
				elseif (anima < animaCost) then
					-- Too little anima: say so and go back to the list.
					player:SendGameMessage(worldMaster, 34115, 0x20, animaCost, anima);
				else
					player:PlayAnimation(0x4000FFA);
					player:SendGameMessage(worldMaster, 34101, 0x20, 3, destAetheryteId, animaCost, anima);
					confirmChoice = callClientFunction(player, "delegateCommand", actor, "eventConfirm", false, false, 1, 138824, false);
					if (confirmChoice == 1) then
						player:PlayAnimation(0x4000FFB);
						player:SendGameMessage(worldMaster, 34105, 0x20);
						--Do teleport
						destination = aetheryteTeleportPositions[destAetheryteId];
						-- Charge only when the teleport goes ahead.
						if (destination ~= nil and player:SpendAnima(animaCost) == false) then
							player:SendGameMessage(worldMaster, 34115, 0x20, animaCost, anima);
							destination = nil;
						end
						if (destination ~= nil) then
							randoPos = getRandomPointInBand(destination[2], destination[4], 3, 5);
							rotation = getAngleFacing(randoPos.x, randoPos.y, destination[2], destination[4]);
							-- Close the teleport menu event, THEN warp — 0x0131 ahead
							-- of the 0x00E2 reload latch is retail's invariant ordering
							-- on every captured transition (see man0l1.lua onStart).
							-- EndEvent after the warp shipped the event teardown into
							-- the client's Now-Loading gap and left the veil stuck.
							-- (Garlemald-Server #46.)
							player:EndEvent();
							GetWorldManager():DoZoneChange(player, destination[1], nil, 0, 2, randoPos.x, destination[3], randoPos.y, rotation);
							return;
						end
					end
					player:EndEvent();
					return;
				end
			end
			
		end
	else
		player:PlayAnimation(0x4000FFA);
		local choice, isInn = callClientFunction(player, "delegateCommand", actor, "eventConfirm", true, false, player:GetHomePointInn(), player:GetHomePoint(), false);		
		if (choice == 1) then
			player:PlayAnimation(0x4000FFB);
			player:SendGameMessage(worldMaster, 34104, 0x20);

			-- Inside a dungeon copy, Return brings you back to the
			-- dungeon's entrance (in the same copy) with HP and MP whole,
			-- instead of out to your home point. Revive() stands a
			-- knocked-out player back up on their client (it does nothing
			-- for one who isn't down; the script's state and HP snapshots
			-- can't tell reliably).
			local entry = dungeonEntrance(player:GetZoneID());
			if (entry ~= nil) then
				player:Revive();
				player:SetHP(player:GetMaxHP());
				player:SetMP(player:GetMaxMP());
				player:EndEvent();
				GetWorldManager():DoPlayerMoveInZone(player, entry[1], entry[2], entry[3], entry[4], 0x11);
				return;
			end

			-- During a battle leve the leve's camp aetheryte is the Return
			-- point (1.18a): revive there, in the same zone, so the leve
			-- keeps running. Warping home left the zone and failed it (#806).
			local leveZone, campX, campY, campZ = player:GetGuildleveCamp();
			if (leveZone ~= nil and leveZone == player:GetZoneID()) then
				player:Revive();
				player:SetHP(player:GetMaxHP());
				player:SetMP(player:GetMaxMP());
				local spot = getRandomPointInBand(campX, campZ, 3, 5);
				player:EndEvent();
				GetWorldManager():DoPlayerMoveInZone(player, spot.x, campY, spot.y, getAngleFacing(spot.x, spot.y, campX, campZ), 0x11);
				return;
			end

			-- Returning while knocked out revives at the home point.
			-- Revive() takes the player out of the dead state (HP and MP
			-- whole, getting-up animation). ChangeState(0) can't: the
			-- server keeps a corpse a corpse, so the player stayed dead
			-- server-side with no regen and lying down (#430).
			if (player:GetHP() == 0) then
				player:Revive();
			end

			-- Same 0x0131-before-0x00E2 ordering as the teleport branch
			-- above: each warping path closes the event first and returns,
			-- so the shared EndEvent at the bottom only serves the
			-- non-warp exits (declined confirm, unset inn slot, unknown
			-- homepoint). (Garlemald-Server #46.)
			if (isInn) then
				--Return to Inn
				if (player:GetHomePointInn() == 1) then
					player:EndEvent();
					GetWorldManager():DoZoneChange(player, 244, nil, 0, 15, -160.048, 0, -165.737, 0);
					return;
				elseif (player:GetHomePointInn() == 2) then
					player:EndEvent();
					GetWorldManager():DoZoneChange(player, 244, nil, 0, 15, 160.048, 0, 154.263, 0);
					return;
				elseif (player:GetHomePointInn() == 3) then
					player:EndEvent();
					GetWorldManager():DoZoneChange(player, 244, nil, 0, 15, 0.048, 0, -5.737, 0);
					return;
				end
			elseif (choice == 1 and isInn == nil) then
				--Return to Homepoint
				destination = aetheryteTeleportPositions[player:GetHomePoint()];
				if (destination ~= nil) then
					randoPos = getRandomPointInBand(destination[2], destination[4], 3, 5);
					rotation = getAngleFacing(randoPos.x, randoPos.y, destination[2], destination[4]);
					player:EndEvent();
					GetWorldManager():DoZoneChange(player, destination[1], nil, 0, 2, randoPos.x, destination[3], randoPos.y, rotation);
					return;
				end
			end
		end
	end	

	player:EndEvent();
end