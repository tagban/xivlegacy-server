require ("global")
require ("quest")

--[[

Quest Script

Name: 	Cutthroat Prices
Code: 	Etc3u3
Id: 	110728
Prereq: Level 15, Any Class

]]

-- Rewards (the client's reward table; EXP from its row, or the level-band estimate)
REWARD_EXP			= 500;

-- Sequence Numbers
SEQ_000	= 0;  -- Talk to Stangyth.
SEQ_001 = 1;  -- Talk to Hasthwab.

-- Actor Class Ids
MOMODI			= 1000841;
STANGYTH		= 1500208;
HASTHWAB		= 1001064;

-- Quest Markers
MRKR_STANGYTH	= 11090301;
MRKR_HATHWAB	= 11090302;

-- Quest Misc
AIRSHIP_PASS_ITEMID	= 11000209;

-- Where the pass flies you: Limsa Lominsa's arrivals counter (zone, x, y, z,
-- rotation), the landing PopulaceFlyingShip uses.
LIMSA_LANDING		= {133, -442.0, 21.0, 179.0, 1.57};

function onStart(player, quest)	
	player:GetItemPackage(INVENTORY_KEYITEMS):AddItem(AIRSHIP_PASS_ITEMID, 1, 1);
	player:SendGameMessage(GetWorldMaster(), 25117, 0x20, AIRSHIP_PASS_ITEMID); -- You obtain a Airship Pass (ULD-LMS).
	quest:StartSequence(SEQ_000);
end

function onFinish(player, quest, completed)
	returnQuestItems(player, quest, completed);
end

function onStateChange(player, quest, sequence)	
	if (sequence == SEQ_ACCEPT) then
		quest:SetENpc(MOMODI, QFLAG_TALK);
	end

	if (sequence == SEQ_000) then
		quest:SetENpc(STANGYTH, QFLAG_TALK);
        quest:SetENpc(MOMODI);
	elseif (sequence == SEQ_001) then
		-- Stangyth is left to his counter: a quest that names him without a
		-- marker runs alongside his booking menu and drops its answer.
		quest:SetENpc(HASTHWAB, QFLAG_REWARD);
	end
end

function onTalk(player, quest, npc, eventName)
	local npcClassId = npc.GetActorClassId();
	local seq = quest:GetSequence();
    
	-- Offer the quest
	if (npcClassId == MOMODI and not player:HasQuest(quest)) then
		local questAccepted = callClientFunction(player, "delegateEvent", player, quest, "processEventMIOUNNEStart"); -- Not a typo, SE's error copy/pasting tsk tsk.
		if (questAccepted == 1) then
			player:AcceptQuest(quest);
		end
		player:EndEvent();
		return;
	end
	
	-- Quest Progress
	if (seq == SEQ_000) then
        if (npcClassId == STANGYTH) then
			-- He takes the pass ("Your vessel will arrive shortly") and you
			-- fly to Limsa, as a bought ticket does.
            callClientFunction(player, "delegateEvent", player, quest, "processEvent_005");
			-- A save from before the pass was a real item holds none: it flies all the same.
			player:GetItemPackage(INVENTORY_KEYITEMS):RemoveItem(AIRSHIP_PASS_ITEMID, 1);
			quest:StartSequence(SEQ_001);
			player:EndEvent();
			GetWorldManager():DoZoneChange(player, LIMSA_LANDING[1], nil, 0, SPAWN_LOADING1,
				LIMSA_LANDING[2], LIMSA_LANDING[3], LIMSA_LANDING[4], LIMSA_LANDING[5]);
			return;
		elseif (npcClassId == MOMODI) then
            callClientFunction(player, "delegateEvent", player, quest, "processEvent_000");
		end
	elseif (seq == SEQ_001) then		
		--Quest Complete
		if (npcClassId == HASTHWAB) then
			-- Room first (#933): with no room, no scene, no reward and no completion.
			if (not questBagHasRoom(player, {{8031121, 1}}, nil, QUEST_BAG_FULL_REWARD)) then
				player:EndEvent();
				return;
			end
			callClientFunction(player, "delegateEvent", player, quest, "processEvent_010");			
			callClientFunction(player, "delegateEvent", player, quest, "sqrwa", REWARD_EXP, 1, 1);
			player:AddExp(REWARD_EXP, player.charaWork.parameterSave.state_mainSkill[0], 0);
			player:GetItemPackage(INVENTORY_NORMAL):AddItem(8031121, 1, 1); -- Cotton Tabard
			player:CompleteQuest(quest);
		end
	end
	
	quest:UpdateENPCs();	
	player:EndEvent();
end

function getJournalInformation(player, quest)
	-- Quest Items (#995): slot 1 the pass while held.
	return player:GetItemPackage(INVENTORY_KEYITEMS):HasItem(AIRSHIP_PASS_ITEMID) and 1 or 0, 0, 0, 0, 0;
end

function getJournalMapMarkerList(player, quest)
    local sequence = quest:getSequence();
    
    if (sequence == SEQ_000) then
		return MRKR_STANGYTH;
    elseif (sequence == SEQ_001) then
        return MRKR_HATHWAB;
    end
end