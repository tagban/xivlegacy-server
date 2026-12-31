require ("global")
require ("quest")

--[[

Quest Script

Name:   Mysteries of the Red Moon
Code:   Etc5l2
Id:     110840
Prereq: Level 20.  Man5l1 (Private Eyes) complete.  [110839]
Notes: 

]]

-- Sequence Numbers
SEQ_000 = 0;  -- Investigate the room.
SEQ_005 = 5;  -- Head to the Arrzaneth Ossuary

-- Actor Class Ids
KOPURU_FUPURU           = 1002047;
BOOK                    = 1200412;
INN_EXIT                = 1090089;
CUTSCENE_PUSH_TRIGGER   = 1090253; -- Already had from capture

-- Quest Markers
MRKR_KOPURU_FUPURU      = 11072201;
MRKR_BOOK               = 11072202;
MRKR_CUTSCENE           = 11072203;

-- Quest Item
ITEM_HIDLIBRAND_DOSSIER = 10011252;

function onStart(player, quest)
    quest:StartSequence(SEQ_000);
end

function onFinish(player, quest)
end


function onStateChange(player, quest, sequence)

    if (sequence == SEQ_ACCEPT) then
        quest:SetENpc(KOPURU_FUPURU, QFLAG_TALK);
    elseif (sequence == SEQ_000) then
        quest:SetENpc(KOPURU_FUPURU, QFLAG_TALK);
        quest:SetENpc(BOOK, QFLAG_TALK);
        quest:SetENpc(INN_EXIT, QFLAG_PUSH, false, true, false, true);
    elseif (sequence == SEQ_005) then
        quest:SetENpc(BOOK);
        quest:SetENpc(KOPURU_FUPURU);
        quest:SetENpc(INN_EXIT, QFLAG_PUSH, false, true, false, true);
        quest:SetENpc(CUTSCENE_PUSH_TRIGGER, QFLAG_PUSH,false, true, false, true);
    end
end

function onTalk(player, quest, npc)
    local sequence = quest:getSequence();
    local classId = npc:GetActorClassId();

    -- Offer the quest
    if (classId == KOPURU_FUPURU and sequence == SEQ_ACCEPT) then
        local questAccepted = callClientFunction(player, "delegateEvent", player, quest, "processEventStart");
		if (questAccepted == 1) then
			player:AcceptQuest(quest);
		end
		player:EndEvent();
		return;	        
    -- Quest Progress        
    elseif (sequence == SEQ_000) then
        if (classId == KOPURU_FUPURU) then
            callClientFunction(player, "delegateEvent", player, quest, "processEvent000_KOPURU");
            GetWorldManager():DoZoneChange(player, 181, "PrivateAreaMasterPast", 5, 15, 0,0,0, player.rotation);
        elseif (classId == BOOK) then
            callClientFunction(player, "delegateEvent", player, quest, "processEvent000");
            quest:UpdateENPCs(); -- Band-aid for a QFLAG_TALK issue
            quest:StartSequence(SEQ_005);
        end
    elseif (sequence == SEQ_005) then
       if (classId == KOPURU_FUPURU) then
            callClientFunction(player, "delegateEvent", player, quest, "processEvent000_KOPURU");
            GetWorldManager():DoZoneChange(player, 181, "PrivateAreaMasterPast", 5, 15, 0,0,0, player.rotation);
        elseif (classId == BOOK) then
            callClientFunction(player, "delegateEvent", player, quest, "processEvent000_BOOK");
        end        
    end
    
    player:EndEvent()
	quest:UpdateENPCs();
end



function onPush(player, quest, npc)
	local classId = npc.GetActorClassId();
	
    
    if (classId == INN_EXIT) then
        choice = callClientFunction(player, "delegateEvent", player, quest, "processEventExit");
        if (choice == 1) then
          player:EndEvent();
          GetWorldManager():DoZoneChange(player, 209, "", 0, 15, -104.296, 203, 162.257, -0.4);
        end
    -- Quest Complete
    elseif (classId == CUTSCENE_PUSH_TRIGGER) then
        -- Room first (#933): with no room, no scene, no EXP and no completion
        -- (the push used to replay the scene and EXP on every walk-in).
        if (not questBagHasRoom(player, {{ITEM_HIDLIBRAND_DOSSIER, 1}}, nil, QUEST_BAG_FULL_REWARD)) then
            player:EndEvent();
            return;
        end
        callClientFunction(player, "delegateEvent", player, quest, "processEvent005_NQ"); 
        --TO-DO: Get the scaled EXP for this sqrwa figured out
        callClientFunction(player, "delegateEvent", player, quest, "sqrwa", QuestExp(quest:GetQuestId()), 1, 1, 9);
        player:AddExp(QuestExp(quest:GetQuestId()), player.charaWork.parameterSave.state_mainSkill[0], 0);
        
        player:SendGameMessage(GetWorldMaster(), 51149, MESSAGE_TYPE_SYSTEM, ITEM_HIDLIBRAND_DOSSIER);
        local itemCheck = giveWantedItem(player);
        if (itemCheck == true) then
            player:CompleteQuest(quest);
        end
    end
    player:EndEvent();
end


function getJournalMapMarkerList(player, quest)
    local sequence = quest:getSequence();

    if (sequence == SEQ_000) then  
        return MRKR_KOPURU_FUPURU;
        -- TO-DO: Check for private area and use MRKR_BOOK in place of this
    elseif (sequence == SEQ_005) then
        return MRKR_CUTSCENE;
    end
end


function giveWantedItem(player)

    local invCheck = player:getItemPackage(INVENTORY_NORMAL):addItem(ITEM_HIDLIBRAND_DOSSIER, 1, 1);
            
    -- The server's addItem queues the item and returns nothing (Meteor
    -- returned an INV_ERROR code), so nil counts as success here, or the
    -- quest never completed after handing over the dossier.
    if (invCheck == nil or invCheck == INV_ERROR_SUCCESS) then
        player:SendGameMessage(GetWorldMaster(), 25246, MESSAGE_TYPE_SYSTEM_ERROR, ITEM_HIDLIBRAND_DOSSIER, 1);
        return true;
    elseif (invCheck == INV_ERROR_ALREADY_HAS_UNIQUE) then
        -- The memorandum is Unique and etc5l3 hands out the same one: the
        -- player already has it, so the quest goes on as if given (#931).
        return true;
    end
end