--[[

AetheryteParent Script

Functions:

eventAetheryteParentSelect(showTeleportMenu, animaAmount, gate1, gate2, gate3, gate4, gate5) - Open Menu
	(a hop to one of the gates costs player:GetGateAnimaCost(), 1 anima)
eventAetheryteParentDesion(sheetId) - Show Homepoint Set Message

eventGLSelect(?) - Open GL selector
eventGLSelectDetail(glid, ?, reward, rewardQuantity, subreward, subrewardQuantity, faction, ?, completed) - Show GL details
eventGLDifficulty() - Open difficulty selector
eventGLStart(glId, difficulty, evaluatingFaction, areaFactionStanding, factionReward, warningBoundByDuty, warningTooFar, warningYouCannotRecieve, warningChangingClass) - Confirmation dialog
eventGLBoost(currentFavor, minNeeded) - Ask player for Guardian Aspect
eventGLPlay(glId, showLeveLink, leveLinkFaction, leveLinkFactionStanding, leveLinkReward, guardianFavorAmount, guardianFavorNeeded, currentDifficulty, jobNameForChange) - Open Menu (GL active version)
eventGLReward (glId, clearTime, missionBonus, difficultyBonus, factionNumber, factionBonus, factionCredit, reward, rewardQuantity, subreward, subrewardQuantity, difficulty) - Open reward window
eventGLJoin () - Ask to join party leader's leve


	--callClientFunction(player, "eventGLBoost", 0xc8, 0xb);	
	--callClientFunction(player, "eventGLReward", 0x2a48, 120, 123, 125, 1, 111, 0, 0xf4241, 5, 0, 0, 3);

--]]

require ("global")
require ("aetheryte")
require ("utils")
require ("guildleve")

function init(npc)
	return false, false, 0, 0;	
end

function onEventStarted(player, aetheryte, triggerName)

	-- First-touch attunement (Garlemald-Server #46, round 5): retail's
	-- order is attunement side-effects FIRST, then the quest beat the same
	-- touch drives (the intro-quest arms below). Same id namespace as
	-- doNormalMenu's HasAetheryteNodeUnlocked(childNodes[n]) gate — the
	-- aetheryte's actor class id (the aetheryteTeleportPositions /
	-- teleportMenuToAetheryte 128xxxx keys). UnlockAetheryteNode persists
	-- to characters_aetherytes (seed 068); TeleportCommand.lua gates its
	-- destinations on the same set, so an aetheryte you have never touched
	-- refuses teleports until you attune here.
	local touchedAetheryteId = aetheryte:GetActorClassId();
	if (player:HasAetheryteNodeUnlocked(touchedAetheryteId) == false) then
		player:UnlockAetheryteNode(touchedAetheryteId);
	end

	-- Main Scenario Intro Quests — attuning the opening-city aetheryte
	-- advances the "go attune" step. Ported from pmeteor's
	-- AetheryteParent.lua:36-62 (garlemald previously omitted this block,
	-- so touching the Camp Bearded Rock aetheryte at man0l1 SEQ_003 never
	-- progressed the quest). Reachable now that the engine dispatches a
	-- non-quest object's own onEventStarted (Garlemald-Server #46 live
	-- test round 2).
	if (player:HasQuest(110002) == true) then
		require ("quests/man/man0l1");
		local quest = player:GetQuest("Man0l1");
		if (quest:GetSequence() == SEQ_003) then
			callClientFunction(player, "delegateEvent", player, quest, "processEvent025");
			quest:StartSequence(SEQ_005);
		end
	elseif (player:HasQuest(110006) == true) then
		require ("quests/man/man0g1");
		local quest = player:GetQuest("Man0g1");
		if (quest:GetSequence() == SEQ_005) then
			if (ENABLE_GL_TUTORIAL) then
				callClientFunction(player, "delegateEvent", player, quest, "processEvent013");
			else
				callClientFunction(player, "delegateEvent", player, quest, "processEvent013_2");
			end
			quest:StartSequence(SEQ_010);
		end
	elseif (player:HasQuest(110010) == true) then
		require ("quests/man/man0u1");
		local quest = player:GetQuest("Man0u1");
		if (quest:GetSequence() == SEQ_005) then
			callClientFunction(player, "delegateEvent", player, quest, "processEvent013");
			quest:StartSequence(SEQ_010);
		end
	end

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
	local childNodes = aetheryteParentLinks[aetheryteId];
	
	local listPosition = 1;
	local activeChildNodes = {0, 0, 0, 0, 0};
	
	if (childNodes ~= nil) then
		if (player:HasAetheryteNodeUnlocked(childNodes[1])) then
			activeChildNodes[listPosition] = childNodes[1];
			listPosition = listPosition+1;
		end
		if (player:HasAetheryteNodeUnlocked(childNodes[2])) then
			activeChildNodes[listPosition] = childNodes[2];
			listPosition = listPosition+1;
		end
		if (player:HasAetheryteNodeUnlocked(childNodes[3])) then
			activeChildNodes[listPosition] = childNodes[3];
			listPosition = listPosition+1;
		end
		if (player:HasAetheryteNodeUnlocked(childNodes[4])) then
			activeChildNodes[listPosition] = childNodes[4];
			listPosition = listPosition+1;
		end
		if (player:HasAetheryteNodeUnlocked(childNodes[5])) then
			activeChildNodes[listPosition] = childNodes[5];
			listPosition = listPosition+1;
		end
	end
	
	local showTeleportOptions = true;
	if (listPosition == 1) then
		showTeleportOptions = false;
	end
	
	local choice = callClientFunction(player, "eventAetheryteParentSelect", showTeleportOptions, player:GetAnima(), activeChildNodes[1], activeChildNodes[2], activeChildNodes[3], activeChildNodes[4], activeChildNodes[5]);
	
	if (choice ~= nil) then 
		--Init Leavequest
		if (choice == -1) then
			doLevequestInit(player, aetheryte);
		--Set Homepoint
		elseif (choice == -2) then
			player:SetHomePoint(aetheryteId);
			callClientFunction(player, "eventAetheryteParentDesion", aetheryteId);
		--View Faction Standings
		elseif (choice == -3) then
			-- the number in parentheses is the player's credit total (#853)
			local credits = { player:GetFactionCredits() };
			player:SendGameMessage(player, aetheryte, 124, 0x20);
			-- one line per faction, its text naming it (125 Broken Blade,
			-- 126 Azeyma's Shields, 127 Horn and Hand) with (rank, credits):
			-- 1st to 3rd, the sponsor of this gate's leves first, as the
			-- Commence window ranks it (#855)
			local order = GetFactionStandingsOrder(aetheryte:GetActorClassId());
			for rank = 1, 3 do
				local faction = order[rank];
				player:SendGameMessage(player, aetheryte, 124 + faction, 0x20, rank, credits[faction]);
			end
		--Teleport to Gate
		elseif (choice > 0) then
			destination = aetheryteTeleportPositions[activeChildNodes[choice]];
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
