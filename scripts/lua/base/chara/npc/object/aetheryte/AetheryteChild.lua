--[[

AetheryteChild Script

Functions:

eventAetheryteChildSelect(showTeleport, parentAetheryteID, animaAmount, animaCost(always 1)): Opens menu
eventAetheryteChildDesion(aetheryteId): "Your homepoint is now X"

eventGLSelect(?) - Open GL selector
eventGLSelectDetail(glid, ?, reward, rewardQuantity, subreward, subrewardQuantity, faction, ?, completed) - Show GL details
eventGLDifficulty() - Open difficulty selector
eventGLStart(glId, difficulty, evaluatingFaction, areaFactionStanding, factionReward, warningBoundByDuty, warningTooFar, warningYouCannotRecieve, warningChangingClass) - Confirmation dialog

eventGLBoost(currentFavor, minNeeded) - Ask player for Guardian Aspect
eventGLPlay(??) - Open Menu (GL active version)
eventGLReward (glId, clearTime, missionBonus, difficultyBonus, factionNumber, factionBonus, factionCredit, reward, rewardQuantity, subreward, subrewardQuantity, difficulty) - Open reward window
eventGLJoin () - Ask to join party leader's leve

--]]

require ("global")
require ("aetheryte")
require ("utils")
require ("guildleve")

function init(npc)
	return false, false, 0, 0;	
end

function onEventStarted(player, aetheryte, triggerName)

	-- First-touch attunement — mirrors AetheryteParent.lua (see its
	-- onEventStarted comment): unlock the touched gate's own node before
	-- anything else so TeleportCommand.lua's attunement gate opens for it.
	-- (Garlemald-Server #46, round 5.)
	local touchedAetheryteId = aetheryte:GetActorClassId();
	if (player:HasAetheryteNodeUnlocked(touchedAetheryteId) == false) then
		player:UnlockAetheryteNode(touchedAetheryteId);
	end

	-- Battle leves run in the server (map-server/src/leve/battle.rs), as
	-- at the camp aetheryte (AetheryteParent.lua). (#827)
	if (player:GetGuildleve() ~= nil) then
		doGuildleveMenu(player, aetheryte);
	else
		doNormalMenu(player, aetheryte);
	end

	player:EndEvent();
end

function doGuildleveMenu(player, aetheryte)

	local glId, difficulty = player:GetGuildleve();
	-- no leve link and no guardian aspect: the server runs neither (#853)
	local choice, lowered = callClientFunction(player, "eventGLPlay", glId, false, 0, 0, 0, 0, 0, difficulty, 2);

	--Adjust difficulty: the client offers only lower ones (#855)
	if (choice == 4 and lowered ~= nil) then
		player:LowerGuildleveDifficulty(lowered);
	--Abandon
	elseif (choice == 6) then
		player:AbandonGuildleve();
	end

end

function doNormalMenu(player, aetheryte)

	local aetheryteId = aetheryte:GetActorClassId();
	local parentNode = aetheryteChildLinks[aetheryteId];
	local menuChoice = callClientFunction(player, "eventAetheryteChildSelect", true, parentNode, player:GetAnima(), player:GetGateAnimaCost());
	
	--Teleport
	if (menuChoice == 2) then
		printf("%ud", parentNode);
		destination = aetheryteTeleportPositions[parentNode];
		-- 1 anima, charged only when the hop goes ahead (34115: not
		-- enough anima, see TeleportCommand.lua).
		if (destination ~= nil and player:SpendAnima(player:GetGateAnimaCost()) == false) then
			player:SendGameMessage(GetWorldMaster(), 34115, 0x20, player:GetGateAnimaCost(), player:GetAnima());
			destination = nil;
		end

		if (destination ~= nil) then
			randoPos = getRandomPointInBand(destination[2], destination[4], 3, 5);
			rotation = getAngleFacing(randoPos.x, randoPos.y, destination[2], destination[4]);
			GetWorldManager():DoZoneChange(player, destination[1], nil, 0, 2, randoPos.x, destination[3], randoPos.y, rotation);
		end
	--Init Levequest
	elseif (menuChoice == -1) then
		doLevequestInit(player, aetheryte);
	--Set Homepoint
	elseif (menuChoice == -2) then
		player:SetHomePoint(aetheryteId);
		callClientFunction(player, "eventAetheryteChildDesion", aetheryteId);
	--View Faction Standing
	elseif (menuChoice == -3) then
		-- the number in parentheses is the player's credit total (#853)
		local credits = { player:GetFactionCredits() };
		player:SendGameMessage(player, aetheryte, 27, 0x20);
		-- one line per faction, its text naming it (28 Broken Blade,
		-- 29 Azeyma's Shields, 30 Horn and Hand) with (rank, credits):
		-- 1st to 3rd, the sponsor of this gate's leves first, as the
		-- Commence window ranks it (#855)
		local order = GetFactionStandingsOrder(aetheryte:GetActorClassId());
		for rank = 1, 3 do
			local faction = order[rank];
			player:SendGameMessage(player, aetheryte, 27 + faction, 0x20, rank, credits[faction]);
		end
	end
end

function doLevequestInit(player, aetheryte)
	local worldMaster = GetWorldMaster();
	::SELECT_LOOP::
	unknown, glId = callClientFunction(player, "eventGLSelect", 0x0);
	if (glId ~= 0) then
		::SELECT_DETAIL::
		guildleveData = GetGuildleveGamedata(glId);
		
		if (guildleveData == nil) then
			player:SendMessage(0x20, "", "An error has occured... aborting.");
			return;
		end
		if (guildleveData.aetheryte ~= aetheryte:GetActorClassId()) then
			player:SendMessage(0x20, "", "This levequest starts at a different camp.");
			goto SELECT_LOOP;
		end
		
		unknown, begin = callClientFunction(player, "eventGLSelectDetail", glId, 0xa, 0xf4241, guildleveData.rewardGil, 0, 0, 0, true, false);
		if (begin) then
			::SELECT_DIFFICULTY::
			player:SendGameMessage(worldMaster, 50014, 0x20); --"Please select a difficulty level. This may be lowered later."
			difficulty = callClientFunction(player, "eventGLDifficulty", glId);			
			if (difficulty == nil) then goto SELECT_DETAIL; end			
			confirmResult = callClientFunction(player, "eventGLStart", glId, difficulty, guildleveData.sponsorFaction, AREA_STANDING, guildleveData.sponsorCredits, 0, 0, 0, 0);
			if (confirmResult == nil) then goto SELECT_DIFFICULTY; else
				-- the server spawns the leve director, the start texts and
				-- the targets (map-server/src/leve/battle.rs)
				player:StartGuildleve(glId, difficulty);
			end
		else
			goto SELECT_LOOP;
		end
	end
end
