require ("global")
require ("quest")

--[[

Quest Script

Name: 	A Call to Arms
Code: 	Etc3u0
Id: 	110695
Prereq: Level 5, Any Class

]]

-- Rewards (the client's reward table; EXP from its row, or the level-band estimate)
REWARD_EXP			= 200;

-- Sequence Numbers
SEQ_000	= 0;  -- Talk to all the ___.
SEQ_001	= 1;  -- Return to Fruhybolg.

-- Actor Class Ids
FRUHYBOLG 		= 1000964;
ZOENGTERBIN 	= 1000784;
LETTICE 		= 1000788;
THIMM 			= 1001439;
VANNES 			= 1001464;
JEGER			= 1000655;

-- Quest Markers
MRKR_FRUHYBOLG		= 11090001;
MRKR_ZOENGTERBIN	= 11090002;
MRKR_LETTICE		= 11090003;
MRKR_THIMM			= 11090004;
MRKR_VANNES			= 11090005;
MRKR_JEGER			= 11090006;

-- Quest Flags
FLAG_TALKED_VANNES 			= 1;
FLAG_TALKED_JEGER	 		= 2;
FLAG_TALKED_LETTICE		 	= 3;
FLAG_TALKED_ZOENGTERBIN		= 4;
FLAG_TALKED_THIMM	 		= 5;

-- Quest Items: each giver's list of names, a key item from their first talk
-- until Fruhybolg takes them all (#995). The client's list names pair with
-- each giver's own words (the Japanese text): Journal slots 1-5 in id order.
LIST_COMPANIONS		= 11000167;	-- Zoengterbin
LIST_CHAMPIONS		= 11000168;	-- Lettice
LIST_IMPOVERISHED	= 11000169;	-- Thimm
LIST_ADORING		= 11000170;	-- Vannes
LIST_ELITE			= 11000171;	-- Jeger
LISTS = { LIST_COMPANIONS, LIST_CHAMPIONS, LIST_IMPOVERISHED, LIST_ADORING, LIST_ELITE };
LIST_OF = {
	[ZOENGTERBIN] = LIST_COMPANIONS,
	[LETTICE] = LIST_CHAMPIONS,
	[THIMM] = LIST_IMPOVERISHED,
	[VANNES] = LIST_ADORING,
	[JEGER] = LIST_ELITE,
};

-- Quest Counters
COUNTER_TALKED              = 0;

function onStart(player, quest)	
	quest:StartSequence(SEQ_000);
end

function onFinish(player, quest, completed)
	returnQuestItems(player, quest, completed);
end

function onStateChange(player, quest, sequence)	
	if (sequence == SEQ_ACCEPT) then
		quest:SetENpc(FRUHYBOLG, QFLAG_TALK);
	end

	local data = quest:GetData();
	if (sequence == SEQ_000) then
        quest:SetENpc(FRUHYBOLG);
		quest:SetENpc(VANNES,       (not data:GetFlag(FLAG_TALKED_VANNES) and QFLAG_TALK or QFLAG_NONE));
		quest:SetENpc(JEGER,   		(not data:GetFlag(FLAG_TALKED_JEGER) and QFLAG_TALK or QFLAG_NONE));
		quest:SetENpc(LETTICE,      (not data:GetFlag(FLAG_TALKED_LETTICE) and QFLAG_TALK or QFLAG_NONE));
		quest:SetENpc(ZOENGTERBIN,  (not data:GetFlag(FLAG_TALKED_ZOENGTERBIN) and QFLAG_TALK or QFLAG_NONE));
		quest:SetENpc(THIMM,        (not data:GetFlag(FLAG_TALKED_THIMM) and QFLAG_TALK or QFLAG_NONE));
	elseif (sequence == SEQ_001) then
		quest:SetENpc(FRUHYBOLG, QFLAG_REWARD);
	end	
end

function onTalk(player, quest, npc, eventName)
	local npcClassId = npc.GetActorClassId();
	local seq = quest:GetSequence();
	local incCounter = false;
    
	-- Offer the quest
	if (npcClassId == FRUHYBOLG and not player:HasQuest(quest)) then
		local questAccepted = callClientFunction(player, "delegateEvent", player, quest, "processEventFhruybolgStart");
		if (questAccepted == 1) then
			player:AcceptQuest(quest);
		end
		player:EndEvent();
		return;
	end
	
	-- Quest Progress
	local data = quest:GetData();
	if (seq == SEQ_000) then
        if (npcClassId == FRUHYBOLG) then
            callClientFunction(player, "delegateEvent", player, quest, "processEventOffersAfter");
		elseif (npcClassId == VANNES) then
			if (not data:GetFlag(FLAG_TALKED_VANNES)) then
				callClientFunction(player, "delegateEvent", player, quest, "processEvent005_V");
				data:SetFlag(FLAG_TALKED_VANNES);
                incCounter = true;
			else
				callClientFunction(player, "delegateEvent", player, quest, "processEvent005_V_2");
			end
		elseif (npcClassId == JEGER) then
			if (not data:GetFlag(FLAG_TALKED_JEGER)) then
				callClientFunction(player, "delegateEvent", player, quest, "processEvent005_J");
				data:SetFlag(FLAG_TALKED_JEGER);
               incCounter = true;
			else
				callClientFunction(player, "delegateEvent", player, quest, "processEvent005_J_2");
			end
		elseif (npcClassId == LETTICE) then
			if (not data:GetFlag(FLAG_TALKED_LETTICE)) then
				callClientFunction(player, "delegateEvent", player, quest, "processEvent005_L");
				data:SetFlag(FLAG_TALKED_LETTICE);	
                incCounter = true;
			else
				callClientFunction(player, "delegateEvent", player, quest, "processEvent005_L_2");
			end
		elseif (npcClassId == ZOENGTERBIN) then
			if (not data:GetFlag(FLAG_TALKED_ZOENGTERBIN)) then
				callClientFunction(player, "delegateEvent", player, quest, "processEvent005_Z");
				data:SetFlag(FLAG_TALKED_ZOENGTERBIN);
                incCounter = true;                
			else
				callClientFunction(player, "delegateEvent", player, quest, "processEvent005_Z_2");
			end
		elseif (npcClassId == THIMM) then
			if (not data:GetFlag(FLAG_TALKED_THIMM)) then
				callClientFunction(player, "delegateEvent", player, quest, "processEvent005_T");
				data:SetFlag(FLAG_TALKED_THIMM);	
                incCounter = true;
			else
				callClientFunction(player, "delegateEvent", player, quest, "processEvent005_T_2");
			end
		end
		        
		-- Increase objective counter & play relevant messages
		if (incCounter == true) then
            player:GetItemPackage(INVENTORY_KEYITEMS):AddItem(LIST_OF[npcClassId], 1, 1);
            attentionMessage(player, 25246, LIST_OF[npcClassId], 1);
            local counterAmount = data:IncCounter(COUNTER_TALKED);

            attentionMessage(player, 51062, 0, counterAmount, 5); -- You have passed on word of the rite. (... of 5)
            
            if (seq000_checkCondition(data)) then -- All people spoken to
                attentionMessage(player, 25225, quest:GetQuestId()); -- "A Call to Arms" objectives complete!
                quest:UpdateENPCs(); -- Band-aid for a QFLAG_TALK issue
                quest:StartSequence(SEQ_001);
            end
        end
        
	elseif (seq == SEQ_001) then
		--Quest Complete
		if (npcClassId == FRUHYBOLG) then
			-- Room first (#933): with no room, no scene, no reward and no completion.
			if (not questBagHasRoom(player, {{8081118, 1}}, nil, QUEST_BAG_FULL_REWARD)) then
				player:EndEvent();
				return;
			end
			callClientFunction(player, "delegateEvent", player, quest, "processEvent010");
			callClientFunction(player, "delegateEvent", player, quest, "sqrwa", REWARD_EXP, 1, 1);
			player:AddExp(REWARD_EXP, player.charaWork.parameterSave.state_mainSkill[0], 0);
			player:GetItemPackage(INVENTORY_NORMAL):AddItem(8081118, 1, 1); -- Sheepskin Leggings
			-- The lists, taken if held (a save from before #995 never had
			-- them), with no scene between the take and the completion.
			for _, item in ipairs(LISTS) do
				player:GetItemPackage(INVENTORY_KEYITEMS):RemoveItem(item, 1);
			end
            player:CompleteQuest(quest);
		end
	end
	quest:UpdateENPCs();	
	player:EndEvent();
end


-- Check if all people are talked to
function seq000_checkCondition(data)
	return (data:GetFlag(FLAG_TALKED_VANNES) and
			data:GetFlag(FLAG_TALKED_JEGER) and
			data:GetFlag(FLAG_TALKED_LETTICE) and
			data:GetFlag(FLAG_TALKED_ZOENGTERBIN) and
			data:GetFlag(FLAG_TALKED_THIMM));
end


-- The journal's Quest Items (#995): slots 1-5 the lists held.
function getJournalInformation(player, quest)
	local keys = player:GetItemPackage(INVENTORY_KEYITEMS);
	local v = {};
	for i, item in ipairs(LISTS) do
		v[i] = keys:HasItem(item) and 1 or 0;
	end
	return v[1], v[2], v[3], v[4], v[5];
end

function getJournalMapMarkerList(player, quest)
    local sequence = quest:getSequence();
	local data = quest:GetData();
    local possibleMarkers = {};
    
    if (sequence == SEQ_000) then
        if (not data:GetFlag(FLAG_TALKED_VANNES)) then table.insert(possibleMarkers, MRKR_VANNES); end
        if (not data:GetFlag(FLAG_TALKED_JEGER)) then table.insert(possibleMarkers, MRKR_JEGER); end
        if (not data:GetFlag(FLAG_TALKED_LETTICE)) then table.insert(possibleMarkers, MRKR_LETTICE); end
        if (not data:GetFlag(FLAG_TALKED_ZOENGTERBIN)) then table.insert(possibleMarkers, MRKR_ZOENGTERBIN); end
        if (not data:GetFlag(FLAG_TALKED_THIMM)) then table.insert(possibleMarkers, MRKR_THIMM); end
    elseif (sequence == SEQ_001) then
        table.insert(possibleMarkers, MRKR_FRUHYBOLG);
    end
    
    return unpack(possibleMarkers)
end