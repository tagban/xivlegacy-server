require ("global")
require ("quest")

--[[

Quest Script

Name: 	A Bitter Oil to Swallow
Code: 	Wld0g3
Id: 	110764
Prereq: Level 17, Any Class

]]

-- Rewards (the client's reward table; EXP from its row, or the level-band estimate)

-- Sequence Numbers
SEQ_000	= 0;  -- Kill Oilbugs.
SEQ_001	= 1;  -- Bring the oil to Chamberliaux at Buscarron's Fold.

-- Actor Class Ids
ENPC_EUGENAIRE 		= 1001190;
ENPC_CHAMBERLIAUX	= 1001610;	-- the sentry at Buscarron's Fold; processEvent_010 is his
BNPC_OILBUG			= 2103910;

-- Quest Markers
MRKR_CHAMBERLIAUX	= 11120201;	-- the client's marker sits at Buscarron's Fold
MRKR_OILBUG_AREA	= 11120202;

-- Counters
COUNTER_QUESTITEM 	= 0;

-- Quest Details
OBJECTIVE_ITEMID	= 11000302;
OBJECTIVE_AMOUNT	= 8;

function onStart(player, quest)	
	quest:StartSequence(SEQ_000);
end

function onFinish(player, quest)
end

function onStateChange(player, quest, sequence)	
	if (sequence == SEQ_ACCEPT) then
		quest:SetENpc(ENPC_EUGENAIRE, QFLAG_TALK);
	elseif (sequence == SEQ_000) then
        quest:SetENpc(ENPC_EUGENAIRE);
		quest:SetENpc(BNPC_OILBUG);
	elseif (sequence == SEQ_001) then
		quest:SetENpc(ENPC_EUGENAIRE);
		quest:SetENpc(ENPC_CHAMBERLIAUX, QFLAG_REWARD);
	end	
end

function onTalk(player, quest, npc, eventName)
	local npcClassId = npc.GetActorClassId();
	local seq = quest:GetSequence();
    
	-- Offer the quest
	if (npcClassId == ENPC_EUGENAIRE and seq == SEQ_ACCEPT) then
		local questAccepted = callClientFunction(player, "delegateEvent", player, quest, "processEventEugenaireStart");
		if (questAccepted == 1) then
			player:AcceptQuest(quest);
		end
		player:EndEvent();
		return;	
	-- Quest Progress
	elseif (seq == SEQ_000) then
        if (npcClassId == ENPC_EUGENAIRE) then
            callClientFunction(player, "delegateEvent", player, quest, "processEvent_000");
		end
	--Quest Complete
	elseif (seq == SEQ_001) then
		if (npcClassId == ENPC_EUGENAIRE) then
			callClientFunction(player, "delegateEvent", player, quest, "processEvent_000");
		elseif (npcClassId == ENPC_CHAMBERLIAUX) then
			-- Room first (#933): with no room, no scene, no reward and no completion.
			if (not questBagHasRoom(player, {{8031227, 1}}, nil, QUEST_BAG_FULL_REWARD)) then
				player:EndEvent();
				return;
			end
			callClientFunction(player, "delegateEvent", player, quest, "processEvent_010");
			callClientFunction(player, "delegateEvent", player, quest, "sqrwa", QuestExp(quest:GetQuestId()), 1, 1);
			player:AddExp(QuestExp(quest:GetQuestId()), player.charaWork.parameterSave.state_mainSkill[0], 0);
			player:GetItemPackage(INVENTORY_NORMAL):AddItem(8031227, 1, 1); -- Cotton Doublet Vest
            player:CompleteQuest(quest);
		end
	end
	
	quest:UpdateENPCs();	
	player:EndEvent();
end

function onKillBNpc(player, quest, bnpc)
	if (quest:GetSequence() == SEQ_000 and bnpc == BNPC_OILBUG) then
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
		return MRKR_OILBUG_AREA;
    elseif (sequence == SEQ_001) then
        return MRKR_CHAMBERLIAUX;
    end
end