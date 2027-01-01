require ("global")
require ("quest")

--[[

Quest Script

Name: 	In the Name of Science
Code: 	Wld0g1
Id: 	110762
Prereq: Level 10, Any Class

]]

-- Rewards (the client's reward table; EXP from its row, or the level-band estimate)
REWARD_EXP			= 300;
REWARD_GIL			= 2500;

-- Sequence Numbers
SEQ_000	= 0;  -- Kill Sabletooth Spriggans.
SEQ_001	= 1;  -- Talk to Marcette.

-- Actor Class Ids
ENPC_MARCETTE 				= 1001583;
BNPC_SABLETOOTH_SPRIGGAN	= 2106214;

-- Quest Markers
MRKR_MARCETTE				= 11120001;
MRKR_SPRIGGAN_AREA			= 11120002;

-- Counters
COUNTER_QUESTITEM 	= 0;

-- Quest Details
OBJECTIVE_ITEMID	= 11000164;
OBJECTIVE_AMOUNT	= 4;

function onStart(player, quest)	
	quest:StartSequence(SEQ_000);
end

function onFinish(player, quest)
end

function onStateChange(player, quest, sequence)	
	if (sequence == SEQ_ACCEPT) then
		quest:SetENpc(ENPC_MARCETTE, QFLAG_TALK);
	elseif (sequence == SEQ_000) then
        quest:SetENpc(ENPC_MARCETTE);
		quest:SetENpc(BNPC_SABLETOOTH_SPRIGGAN);
	elseif (sequence == SEQ_001) then
		quest:SetENpc(ENPC_MARCETTE, QFLAG_REWARD);
	end	
end

function onTalk(player, quest, npc, eventName)
	local npcClassId = npc.GetActorClassId();
	local seq = quest:GetSequence();
    
	-- Offer the quest
	if (npcClassId == ENPC_MARCETTE and seq == SEQ_ACCEPT) then
		local questAccepted = callClientFunction(player, "delegateEvent", player, quest, "processEventAtellouneStart");
		if (questAccepted == 1) then
			player:AcceptQuest(quest);
		end
		player:EndEvent();
		return;	
	-- Quest Progress
	elseif (seq == SEQ_000) then
        if (npcClassId == ENPC_MARCETTE) then
            callClientFunction(player, "delegateEvent", player, quest, "processEvent000_2");
		end
	--Quest Complete
	elseif (seq == SEQ_001) then
		if (npcClassId == ENPC_MARCETTE) then
			-- Room first (#933): with no room, no scene, no reward and no completion.
			if (not questBagHasRoom(player, {{8031514, 1}}, nil, QUEST_BAG_FULL_REWARD)) then
				player:EndEvent();
				return;
			end
			callClientFunction(player, "delegateEvent", player, quest, "processEvent010");
			callClientFunction(player, "delegateEvent", player, quest, "sqrwa", REWARD_EXP, 1, 1);
			player:AddExp(REWARD_EXP, player.charaWork.parameterSave.state_mainSkill[0], 0);
			player:AddGil(REWARD_GIL);
			player:GetItemPackage(INVENTORY_NORMAL):AddItem(8031514, 1, 1); -- Dodoskin Harness
            player:CompleteQuest(quest);
		end
	end
	
	quest:UpdateENPCs();	
	player:EndEvent();
end

function onKillBNpc(player, quest, bnpc)
	if (quest:GetSequence() == SEQ_000 and bnpc == BNPC_SABLETOOTH_SPRIGGAN) then
		local counterAmount = quest:GetData():IncCounter(COUNTER_QUESTITEM);
		attentionMessage(player, 25226, OBJECTIVE_ITEMID, 1, counterAmount, OBJECTIVE_AMOUNT); -- You obtain <item> (X of Y)
        if (counterAmount >= OBJECTIVE_AMOUNT) then
			attentionMessage(player, 25225, quest:GetQuestId()); -- Objectives complete!
			quest:StartSequence(SEQ_001);
		end
	end
end

function getJournalInformation(player, quest)
	return quest:GetData():GetCounter(COUNTER_QUESTITEM), 0, 0, 0, 0;
end

function getJournalMapMarkerList(player, quest)
    local sequence = quest:getSequence();
    
    if (sequence == SEQ_000) then
		return MRKR_SPRIGGAN_AREA;
    elseif (sequence == SEQ_001) then
        return MRKR_MARCETTE;
    end
end