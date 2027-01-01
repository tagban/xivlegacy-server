require ("global")
require ("quest")

--[[

Quest Script

Name: 	Dressed to Be Killed
Code: 	Etc1u2
Id: 	110677
Prereq: Level 45, Any DoW/DoM

]]

-- Rewards (items/gil: ZAM and the client's reward table; the EXP is an estimate)

-- Sequence Numbers
SEQ_000	= 0;  -- Kill Dapper Cadaver.
SEQ_001	= 1;  -- Talk to Tutubuki.

-- Actor Class Ids
ENPC_TUTUBUKI 		= 1001141;
BNPC_DAPPER_CADAVER	= 2101816;

-- Quest Markers
MRKR_CADAVER_AREA	= 11067701;
MRKR_TUTUBUKI		= 11067702;

-- Quest Details
OBJECTIVE_ITEMID	= 11000155;

function onStart(player, quest)	
	quest:StartSequence(SEQ_000);
end

function onFinish(player, quest)
end

function onStateChange(player, quest, sequence)	
	if (sequence == SEQ_ACCEPT) then
		quest:SetENpc(ENPC_TUTUBUKI, QFLAG_TALK);
	elseif (sequence == SEQ_000) then
        quest:SetENpc(ENPC_TUTUBUKI);
		quest:SetENpc(BNPC_DAPPER_CADAVER);
	elseif (sequence == SEQ_001) then
		quest:SetENpc(ENPC_TUTUBUKI, QFLAG_REWARD);
	end	
end

function onTalk(player, quest, npc, eventName)
	local npcClassId = npc.GetActorClassId();
	local seq = quest:GetSequence();
    
	-- Offer the quest
	if (npcClassId == ENPC_TUTUBUKI and seq == SEQ_ACCEPT) then
		local questAccepted = callClientFunction(player, "delegateEvent", player, quest, "processEventTutubukiStart", 0, OBJECTIVE_AMOUNT);
		if (questAccepted == 1) then
			player:AcceptQuest(quest);
		end
		player:EndEvent();
		return;	
	-- Quest Progress
	elseif (seq == SEQ_000) then
        if (npcClassId == ENPC_TUTUBUKI) then
            callClientFunction(player, "delegateEvent", player, quest, "processEvent000_2", 0, OBJECTIVE_AMOUNT);
		end
	--Quest Complete
	elseif (seq == SEQ_001) then
		if (npcClassId == ENPC_TUTUBUKI) then
			-- Room first (#933): with no room, no scene, no reward and no completion.
			if (not questBagHasRoom(player, {{8031825, 1}}, nil, QUEST_BAG_FULL_REWARD)) then
				player:EndEvent();
				return;
			end
			callClientFunction(player, "delegateEvent", player, quest, "processEvent010");
			callClientFunction(player, "delegateEvent", player, quest, "sqrwa", QuestExp(quest:GetQuestId()), 1, 1);
			player:AddExp(QuestExp(quest:GetQuestId()), player.charaWork.parameterSave.state_mainSkill[0], 0);
			player:GetItemPackage(INVENTORY_NORMAL):AddItem(8031825, 1, 1); -- Woolen Cowl
            player:CompleteQuest(quest);
		end
	end
	
	quest:UpdateENPCs();	
	player:EndEvent();
end

function onKillBNpc(player, quest, bnpc)
	if (bnpc == BNPC_DAPPER_CADAVER) then
		player:SendGameMessage(GetWorldMaster(), 50041, 0x20, 3101818, 1, 1); -- The <dispName> has been defeated. (X of Y)
		player:SendGameMessage(GetWorldMaster(), 25246, 0x20, OBJECTIVE_ITEMID, 1); -- You obtain <item>
        attentionMessage(player, 25225, quest:GetQuestId()); -- Objectives complete!
		quest:StartSequence(SEQ_001);
	end
end

-- Quest Items (#995): slot 1 lists the item the cadaver drops (11000155,
-- never a bag item here: the kill only says it is obtained) from 1 up,
-- so it shows once the cadaver is down. COUNTER_QUESTITEM was never
-- defined, so the counter read always gave 0.
function getJournalInformation(player, quest)
	return quest:GetSequence() == SEQ_001 and 1 or 0, 0, 0, 0, 0;
end

function getJournalMapMarkerList(player, quest)
    local sequence = quest:getSequence();
    
    if (sequence == SEQ_000) then
		return MRKR_CADAVER_AREA;
    elseif (sequence == SEQ_001) then
        return MRKR_TUTUBUKI;
    end
end