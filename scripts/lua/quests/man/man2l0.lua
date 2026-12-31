require ("global")
require ("quest")
require ("questbattle")

--[[

Quest Script

Name: 	Never the Twain Shall Meet
Code: 	Man2l0
Id: 	110004
Prereq: Legends Adrift (Man1l0 - 110003)

]]

-- Sequence Numbers
SEQ_000	= 0;  	-- Talk to Captain Hob.
SEQ_010	= 10;  	-- Ship instance, enter the hold.
SEQ_015	= 15;  	-- Exit the hold, go back upstairs.
SEQ_020	= 20;  	-- Duty: Emerick and Merodaulyn quarrel on deck; pick a side
					-- (content SimpleContentMan2l001)
SEQ_035	= 35;  	-- Head to Baderon and chat.
SEQ_037	= 37;  	-- Head to outcrop in La Noscea.
SEQ_040	= 40;  	-- Talk to Baderon on the Link Pearl
SEQ_042	= 42;  	-- Enter and push at the MSK guild.
SEQ_045	= 45;  	-- Talk to Isaudorel
SEQ_050	= 50;  	-- Head to God's Grip push, talk with Blackburn.
SEQ_055	= 55;  	-- Continue to the other push with Y'shtola in the subecho.
SEQ_060	= 60;  	-- Return to Baderon for the reward (the client's journal has no
					-- step for it; its ending completed the quest by itself).
SEQ_065	= 65;  	-- Unused? Talks about the meteor shower and the Ascian stealing the key.
SEQ_070	= 70;  	-- Unused? Talks about heading to Ul'dah

-- Quest Actors
BADERON 					= 1000137;
YSHTOLA 					= 1000001;
HOB							= 1000151;
ISAUDOREL					= 1000152;
BARRACUDA_KNIGHT1			= 1000183;
BARRACUDA_KNIGHT2			= 1000184;
TRIGGER_DOCKS				= 1090386;
EVENTDOOR_SHIP1				= 1090098;
EVENTDOOR_SHIP2				= 1090099;
TRIGGER_DUTYSTART			= 1090085;
TRIGGER_MSK					= 1090003;
TRIGGER_SEAFLD1				= 1090082;
TRIGGER_SEAFLD2				= 1090086;
TRIGGER_SEAFLD3				= 1090087;

-- The deck duty: Emerick and Merodaulyn (battle npcs 3460/3461, classes
-- 2290011/2290012), and where the duty puts you (zone, x, y, z, rot).
MAN2L0_DUELISTS			= { 3460, 3461 };
DUEL_SPOT				= {192, 1820.5, 11.85, 1830.5, 3.14};

-- Quest Markers (the journal map's own, in step order)
MRKR_HOB				= 11000401;
MRKR_SHIP_DECK			= 11000402;
MRKR_SHIP_HOLD			= 11000403;
MRKR_OUTCROP			= 11000404;
MRKR_MSK				= 11000405;
MRKR_ISAUDOREL			= 11000406;
MRKR_GODS_GRIP			= 11000407;
MRKR_GODS_GRIP_ECHO		= 11000408;
MRKR_BADERON			= 11000409;

-- Msg packs for the Npc LS
NPCLS_MSGS = {
	{40, 41} 	-- SEQ_040
};

function onStart(player, quest)	
	quest:StartSequence(SEQ_000);
end

function onFinish(player, quest)
end

function onStateChange(player, quest, sequence)
	local data = quest:GetData();

	if (sequence == SEQ_ACCEPT) then
		quest:SetENpc(BADERON, QFLAG_TALK);
	elseif (sequence == SEQ_000) then
		quest:SetENpc(TRIGGER_DOCKS, QFLAG_PUSH, false, true);
		quest:SetENpc(HOB, QFLAG_TALK);
		quest:SetENpc(BADERON);
	elseif (sequence == SEQ_010) then
		quest:SetENpc(TRIGGER_DOCKS, QFLAG_NONE, false, true);
		quest:SetENpc(HOB);
		quest:SetENpc(BARRACUDA_KNIGHT1);
		quest:SetENpc(BARRACUDA_KNIGHT2);
		quest:SetENpc(EVENTDOOR_SHIP1, QFLAG_PUSH, false, true);
	elseif (sequence == SEQ_015) then
		quest:SetENpc(TRIGGER_DOCKS, QFLAG_NONE, false, true);
		quest:SetENpc(HOB);
		quest:SetENpc(BARRACUDA_KNIGHT1);
		quest:SetENpc(BARRACUDA_KNIGHT2);
		quest:SetENpc(EVENTDOOR_SHIP2, QFLAG_PUSH, false, true);
		quest:SetENpc(TRIGGER_DUTYSTART, QFLAG_PUSH, false, true);
	elseif (sequence == SEQ_020) then
		-- A lost duel leaves you on deck with the trigger live.
		quest:SetENpc(HOB);
		quest:SetENpc(BARRACUDA_KNIGHT1);
		quest:SetENpc(BARRACUDA_KNIGHT2);
		quest:SetENpc(TRIGGER_DUTYSTART, QFLAG_PUSH, false, true);
	elseif (sequence == SEQ_035) then
		quest:SetENpc(BADERON, QFLAG_TALK);
	elseif (sequence == SEQ_037) then
		quest:SetENpc(TRIGGER_SEAFLD1, QFLAG_PUSH, false, true);
		quest:SetENpc(BADERON);
	elseif (sequence == SEQ_042) then
		quest:SetENpc(TRIGGER_MSK, QFLAG_PUSH, false, true);
		quest:SetENpc(BADERON);
	elseif (sequence == SEQ_045) then
		quest:SetENpc(ISAUDOREL, QFLAG_TALK);
	elseif (sequence == SEQ_050) then
		quest:SetENpc(TRIGGER_SEAFLD2, QFLAG_PUSH, false, true);
	elseif (sequence == SEQ_055) then
		quest:SetENpc(TRIGGER_SEAFLD3, QFLAG_PUSH, false, true);
		quest:SetENpc(YSHTOLA);
	elseif (sequence == SEQ_060) then
		quest:SetENpc(BADERON, QFLAG_REWARD);
	end	
	
end

function onTalk(player, quest, npc)
	local sequence = quest:getSequence();
	local classId = npc:GetActorClassId();

	if (sequence == SEQ_ACCEPT) then
		if (classId == BADERON) then
			callClientFunction(player, "delegateEvent", player, quest, "processEvent000");
			player:EndEvent();
			player:AcceptQuest(quest, true);
			return;
		end
	elseif (sequence == SEQ_000) then		
		if (classId == HOB) then
			callClientFunction(player, "delegateEvent", player, quest, "processEvent010");			
			quest:StartSequence(SEQ_010);
			player:EndEvent();
			GetWorldManager():DoZoneChange(player, 192, "PrivateAreaMasterPast", 0, 0, 1832.243, 16.352, 1834.965, 1.584);
			return;
		elseif (classId == BADERON) then
			callClientFunction(player, "delegateEvent", player, quest, "processEvent010_3");
		end
	elseif (sequence >= SEQ_010 and sequence <= SEQ_020) then
		if (onTalk_shipSequences(player, quest, npc, classId, sequence) == 1) then
			return;
		end
	elseif (sequence == SEQ_035) then
		if (classId == BADERON) then
			callClientFunction(player, "delegateEvent", player, quest, "processEvent050");
			quest:StartSequence(SEQ_037);
		end		
	elseif (sequence == SEQ_037) then
		if (classId == BADERON) then
			callClientFunction(player, "delegateEvent", player, quest, "processEvent050_2");
		end	
	elseif (sequence == SEQ_042) then
		if (classId == BADERON) then
			callClientFunction(player, "delegateEvent", player, quest, "processEvent060_2");
		end
	elseif (sequence == SEQ_045) then
		if (classId == ISAUDOREL) then
			callClientFunction(player, "delegateEvent", player, quest, "processEvent075");
			quest:StartSequence(SEQ_050);
		end
	elseif (sequence == SEQ_055) then
		if (classId == YSHTOLA) then
			callClientFunction(player, "delegateEvent", player, quest, "processEvent080_2");
		end
	elseif (sequence == SEQ_060) then
		-- The reward runs from a talk: a notice event can't drive the
		-- reward window (it parked until disconnect in Beckon of the
		-- Elementals).
		if (classId == BADERON) then
			callClientFunction(player, "delegateEvent", player, quest, "sqrwa", 500, 1, 1, 2);
			callClientFunction(player, "delegateEvent", player, quest, "processEvent081_2", 1);
			-- Completion reward from the client's quest reward sheet: 500 EXP + 30,000 gil,
			-- paid together with the completion, after the last scene.
			player:AddExp(500, player.charaWork.parameterSave.state_mainSkill[0], 0);
			player:AddGil(30000);
			player:EndEvent();
			player:CompleteQuest(quest);
			return;
		end
	end	
	
	player:EndEvent();
	quest:UpdateENPCs();
end

function onTalk_shipSequences(player, quest, npc, classId, sequence)
	if (classId == HOB) then
		-- Hob stands at the docks (man2l0_instance_hob, Limsa's
		-- PrivateAreaMasterPast 8), on the ship (man2l0_echo_hob, zone 192)
		-- and in town.
		local hobSpawn = npc:GetUniqueId();
		if (hobSpawn == "man2l0_instance_hob") then
			local returnToShip = callClientFunction(player, "delegateEvent", player, quest, "processEvent010_2");
			if (returnToShip == 1) then
				player:EndEvent();				
				if (sequence == SEQ_015 or sequence == SEQ_020) then
					GetWorldManager():DoZoneChange(player, 192, "PrivateAreaMasterPast", 0, 0, 1828.785, 11.852, 1829.20, -1.675);
				else
					GetWorldManager():DoZoneChange(player, 192, "PrivateAreaMasterPast", 0, 0, 1832.243, 16.352, 1834.965, 1.584);
				end
				return 1;
			end
		elseif (hobSpawn == "man2l0_echo_hob") then
			local returnToPublic = callClientFunction(player, "delegateEvent", player, quest, "processEvent011_2");
			if (returnToPublic == 1) then
				player:EndEvent();
				GetWorldManager():DoZoneChange(player, 230, nil, 0, 15, -639.325, 1, 403.967, 1.655);
				return 1;
			end
		else
			callClientFunction(player, "delegateEvent", player, quest, "processEvent010_3");
		end
	elseif (classId == BARRACUDA_KNIGHT1) then
		callClientFunction(player, "delegateEvent", player, quest, "processEvent011_3");
	elseif (classId == BARRACUDA_KNIGHT2) then
		callClientFunction(player, "delegateEvent", player, quest, "processEvent011_4");
	end		
end

function onPush(player, quest, npc)
	local data = quest:GetData();
	local sequence = quest:getSequence();
	local classId = npc:GetActorClassId();
	
	if (sequence >= SEQ_000 and sequence <= SEQ_020) then
		if (classId == TRIGGER_DOCKS) then
			player:EndEvent();
			GetWorldManager():WarpToPrivateArea(player, "PrivateAreaMasterPast", 8, -631.93, 2, 391.75, -0.05);
			return;
		end
		if (sequence == SEQ_010) then
			if (classId == EVENTDOOR_SHIP1) then
				callClientFunction(player, "delegateEvent", player, quest, "processEvent012");
				quest:StartSequence(SEQ_015);
				player:EndEvent();
				GetWorldManager():WarpToPrivateArea(player, "PrivateAreaMasterPast", 1, 1823.579, -61.65, 1816.102, 2.42);
				return;
			end
		elseif (sequence == SEQ_015) then
			if (classId == EVENTDOOR_SHIP2) then
				player:EndEvent();
				GetWorldManager():WarpToPrivateArea(player, "PrivateAreaMasterPast", 0, 1821.675, 10.352, 1814.964, 2.288);
				return;
			elseif (classId == TRIGGER_DUTYSTART) then
				local result = callClientFunction(player, "delegateEvent", player, quest, "contentsJoinAskInBasaClass");
				if (result == 1) then
					-- Emerick and Merodaulyn at each other's throats: pick a
					-- side (or stay out of it). The director finishes it.
					quest:StartSequence(SEQ_020);
					questBattle.start(player, "Man2l001", DUEL_SPOT, "Quest/QuestDirectorMan2l001");
					return;
				end
				player:EndEvent();
			end
		elseif (sequence == SEQ_020) then
			-- Back on deck after a lost duel: the trigger takes you back in.
			if (classId == TRIGGER_DUTYSTART) then
				local result = callClientFunction(player, "delegateEvent", player, quest, "contentsJoinAskInBasaClass");
				if (result == 1) then
					questBattle.start(player, "Man2l001", DUEL_SPOT, "Quest/QuestDirectorMan2l001");
					return;
				end
				player:EndEvent();
			elseif (classId == EVENTDOOR_SHIP2) then
				player:EndEvent();
				GetWorldManager():WarpToPrivateArea(player, "PrivateAreaMasterPast", 0, 1821.675, 10.352, 1814.964, 2.288);
				return;
			end
		end
	elseif (sequence == SEQ_037 and classId == TRIGGER_SEAFLD1) then
		callClientFunction(player, "delegateEvent", player, quest, "processEvent060");
		quest:NewNpcLsMsg(1);
		quest:StartSequence(SEQ_040);
	elseif (sequence == SEQ_042 and classId == TRIGGER_MSK) then
		callClientFunction(player, "delegateEvent", player, quest, "processEvent070");
		quest:StartSequence(SEQ_045);
	elseif (sequence == SEQ_050 and classId == TRIGGER_SEAFLD2) then
		callClientFunction(player, "delegateEvent", player, quest, "processEvent080");
		quest:StartSequence(SEQ_055);
		GetWorldManager():DoZoneChange(player, 128, "PrivateAreaMasterPast", 3, 0, 198.314, 25.928, 1186.126, 1.6);
	elseif (sequence == SEQ_055 and classId == TRIGGER_SEAFLD3) then
		callClientFunction(player, "delegateEvent", player, quest, "processEvent081");
		player:EndEvent();
		quest:StartSequence(SEQ_060);
		GetWorldManager():DoZoneChange(player, 133, nil, 0, 15, -435.501, 40, 202.698, -2.152);
		return;
	end	
	
	player:EndEvent();
	quest:UpdateENPCs();
end

-- The duel is over (director QuestDirectorMan2l001): the deck scenes, then
-- back to Limsa. man2l020 ends with an after-warp fade; the warp is it.
function finishMan2l0Duel(player, quest)
	callClientFunction(player, "delegateEvent", player, quest, "processEvent020", 1);
	quest:StartSequence(SEQ_035);
	player:EndEvent();
	player:SetMod(modifiersGlobal.MinimumHpLock, 0);
	player:GetZone():ContentFinished();
	GetWorldManager():DoZoneChange(player, 230, nil, 0, 15, -639.325, 1, 403.967, 1.655);
end

-- A lost duel: back on deck by Hob, outside the trigger.
function warpToDeck(player)
	GetWorldManager():DoZoneChange(player, 192, "PrivateAreaMasterPast", 0, 15, 1819.0, 11.85, 1830.5, 1.55);
end

function onNotice(player, quest, target)
	player:EndEvent();
end

function onNpcLS(player, quest, from, msgStep)
	local sequence = quest:getSequence();
	local msgPack;

	if (from == 1) then
		-- The latest call made by this step: one can be opened late.
		if (sequence >= SEQ_040) then
			msgPack = 1;
		end
		local line = nextNpcLsLine(quest, NPCLS_MSGS, msgPack, msgStep);
		if (line == nil) then
			player:EndEvent();
			return;
		end

		-- Quick way to handle all msgs nicely.
		player:SendGameMessageLocalizedDisplayName(quest, line, MESSAGE_TYPE_NPC_LINKSHELL, 1000015);
		if (msgStep >= #NPCLS_MSGS[msgPack]) then
			quest:EndOfNpcLsMsgs();
		else
			quest:ReadNpcLsMsg();
		end
		
		-- Handle anything else
		if (sequence == SEQ_040) then
			quest:StartSequenceForNpcLs(SEQ_042);
		end
	end
	
	player:EndEvent();
end

function getJournalInformation(player, quest)
	return 40, 40, 40;
end

function getJournalMapMarkerList(player, quest)
	local sequence = quest:getSequence();

	if (sequence == SEQ_000) then
		return MRKR_HOB;
	elseif (sequence == SEQ_010) then
		return MRKR_SHIP_DECK;
	elseif (sequence == SEQ_015) then
		return MRKR_SHIP_HOLD;
	elseif (sequence == SEQ_035 or sequence == SEQ_060) then
		return MRKR_BADERON;
	elseif (sequence == SEQ_037) then
		return MRKR_OUTCROP;
	elseif (sequence == SEQ_042) then
		return MRKR_MSK;
	elseif (sequence == SEQ_045) then
		return MRKR_ISAUDOREL;
	elseif (sequence == SEQ_050) then
		return MRKR_GODS_GRIP;
	elseif (sequence == SEQ_055) then
		return MRKR_GODS_GRIP_ECHO;
	end
end