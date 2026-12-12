require ("global")
require ("quest")

--[[

Quest Script

Name:   The Usual Suspect 
Code:   Etc5u1
Id:     110849
Prereq: Level 15. [110828 Etc5g0 / 110838 Etc5l0 / 110848 Etc5u0]
Notes:  Rewards 500 exp

]]

-- Sequence Numbers
SEQ_000 = 0;  
SEQ_010 = 10;  

-- Actor Class Ids
OTOPA_POTTOPA           = 1000864;
HOURGLASS_BED           = 1200380;
GAUWYN_THE_GANNET       = 1002065;
HILDIBRAND              = 1001995;
NASHU_MHAKARACCA        = 1001996;
PRIVATE_AREA_ENTRANCE   = 1090085;
PRIVATE_AREA_EXIT       = 1290002;
TEXT_LEAVING_AREA       = 34109; -- "You are about to leave the area."

-- DefaultTalk NPCs?
UBOKHN                  = 1000668;
VANNES                  = 1001464;
XDHILOGO                = 1001466;
DARIUSTEL               = 1001467;
GUENCEN                 = 1001468;

-- Quest Items
ITEM_WANTED_GAUWYN      = 10011243;

-- Quest Markers
MRKR_COLISEUM           = 11092101;
MRKR_GAUWYN             = 11092102;
MRKR_OTOPA_POTTOPA      = 11092103;



function onStart(player, quest)
    quest:StartSequence(SEQ_000);
end

function onFinish(player, quest)
end


function onStateChange(player, quest, sequence)
    if (sequence == SEQ_ACCEPT) then
        local hasQuestItem = player:GetItemPackage(INVENTORY_NORMAL):HasItem(ITEM_WANTED_GAUWYN);

        if (hasQuestItem == false) then 
            quest:SetENpc(OTOPA_POTTOPA, QFLAG_TALK);
        end
        -- The inn bed is not claimed here: its own script (ObjectBed.lua)
        -- runs the sleep/log-out menu and starts this quest from it.
        -- Claimed by the offer, the talk went to this onTalk and no menu showed. 
    end
    
    if (sequence == SEQ_000) then
        quest:SetENpc(OTOPA_POTTOPA);
        quest:SetENpc(GAUWYN_THE_GANNET, QFLAG_TALK);
        quest:SetENpc(HILDIBRAND);
        quest:SetENpc(NASHU_MHAKARACCA);
        
        --flagType, isTalkEnabled, isPushEnabled, isEmoteEnabled, isSpawned
        quest:SetENpc(PRIVATE_AREA_ENTRANCE, QFLAG_PUSH, false, true, false, true);
        quest:SetENpc(PRIVATE_AREA_EXIT, QFLAG_NONE, false, true); -- the instance's way out (its circles warn, then leave)
    elseif (sequence == SEQ_010) then 
        quest:SetENpc(OTOPA_POTTOPA, QFLAG_REWARD);
        quest:SetENpc(GAUWYN_THE_GANNET);
        quest:SetENpc(HILDIBRAND);
        quest:SetENpc(NASHU_MHAKARACCA);
        quest:SetENpc(PRIVATE_AREA_EXIT, QFLAG_NONE, false, true); -- the instance's way out (its circles warn, then leave)
    end
end

function onTalk(player, quest, npc)
    local sequence = quest:getSequence();
    local classId = npc:GetActorClassId();
    
    if (sequence == SEQ_ACCEPT) then
        if (classId == OTOPA_POTTOPA) then
            local hasQuestItem = player:GetItemPackage(INVENTORY_NORMAL):HasItem(ITEM_WANTED_GAUWYN);
            
            if (not hasQuestItem) then
                callClientFunction(player, "delegateEvent", player, quest, "processEventOTOPAPOTTOPAStart");
                giveWantedItem(player);
                npc:SetQuestGraphic(player, QFLAG_NONE);
            else
                callClientFunction(player, "delegateEvent", player, quest, "processEventOTOPAPOTTOPAStart_2");
            end
            
            player:SendGameMessage(player, GetWorldMaster(), 51148, MESSAGE_TYPE_SYSTEM, 10011243, 3071);
        end
        
    elseif (sequence == SEQ_000) then
        if (classId == OTOPA_POTTOPA) then
            callClientFunction(player, "delegateEvent", player, quest, "processEvent_000_1");
        elseif (classId == GAUWYN_THE_GANNET) then
            callClientFunction(player, "delegateEvent", player, quest, "processEvent_010");
            attentionMessage(player, 25225, quest.GetQuestId()); -- objectives complete!
            quest:UpdateENPCs(); -- Band-aid for a QFLAG_TALK issue
            quest:StartSequence(SEQ_010);
            -- The instance has no exit circle. Walking out of it crosses into
            -- the Steps of Nald (175) still inside the instance, where Otopa
            -- Pottopa is not shown, so the quest can't be turned in.
            -- Send the player back to the open city, as Etc5l1 does.
            GetWorldManager():WarpToPublicArea(player);
        elseif (classId == HILDIBRAND) then
            callClientFunction(player, "delegateEvent", player, quest, "processEvent_010_1");
        elseif (classId == NASHU_MHAKARACCA) then
            callClientFunction(player, "delegateEvent", player, quest, "processEvent_010_2");
        end
        
    elseif (sequence == SEQ_010) then
        if (classId == HILDIBRAND) then
            callClientFunction(player, "delegateEvent", player, quest, "processEvent_010_1");
        elseif (classId == NASHU_MHAKARACCA) then
            callClientFunction(player, "delegateEvent", player, quest, "processEvent_010_2");
        elseif (classId == GAUWYN_THE_GANNET) then
            callClientFunction(player, "delegateEvent", player, quest, "processEvent_010_3");     
        elseif (classId == OTOPA_POTTOPA) then
            callClientFunction(player, "delegateEvent", player, quest, "processEvent_020"); 
			callClientFunction(player, "delegateEvent", player, quest, "sqrwa", 500, 1, 1);
			player:AddExp(500, player.charaWork.parameterSave.state_mainSkill[0], 0);
            player:CompleteQuest(quest); 
            player:SendGameMessage(player, GetWorldMaster(), 51148, MESSAGE_TYPE_SYSTEM, 10011243, 2075); -- Log out in The Roost w/ item.
        end
    end
    
    player:EndEvent()
	quest:UpdateENPCs();
end


function onPush(player, quest, npc, eventName)
	local npcClassId = npc.GetActorClassId();
	
    player:EndEvent();
    if (npcClassId == PRIVATE_AREA_EXIT) then
        -- Walking away from the instance: "caution" warns, "exit" leaves it.
        if (eventName == "caution") then
            player:SendGameMessage(player, GetWorldMaster(), TEXT_LEAVING_AREA, 0x20);
        elseif (eventName == "exit") then
            GetWorldManager():WarpToPublicArea(player);
        end
    elseif (npcClassId == PRIVATE_AREA_ENTRANCE) then
        --TO-DO: Fill in the # below for the privateArea when it's made
        GetWorldManager():WarpToPrivateArea(player, "PrivateAreaMasterPast", 5, -206.712, 195.148, 151.064, 1.821);
    end
end



function getJournalInformation(player, quest)
end


function getJournalMapMarkerList(player, quest)
    local sequence = quest:getSequence();

    if (sequence == SEQ_000) then  
        return MRKR_COLISEUM -- TO-DO:  Add a check for that specific private area and have it return MRKR_GAUWYN?
    elseif (sequence == SEQ_010) then
        return MRKR_OTOPA_POTTOPA
    end
end


function giveWantedItem(player)

    local invCheck = player:getItemPackage(INVENTORY_NORMAL):addItem(ITEM_WANTED_GAUWYN, 1, 1);
            
    if (invCheck == INV_ERROR_FULL) then
        -- Your inventory is full.
        player:SendGameMessage(player, GetWorldMaster(), 60022, MESSAGE_TYPE_SYSTEM_ERROR);
    elseif (invCheck == INV_ERROR_ALREADY_HAS_UNIQUE) then
        -- You cannot have more than one <itemId> <quality> in your possession at any given time.
        player:SendGameMessage(player, GetWorldMaster(), 40279, MESSAGE_TYPE_SYSTEM_ERROR, ITEM_WANTED_GAUWYN, 1);
    elseif (invCheck == INV_ERROR_SYSTEM_ERROR) then
        player:SendMessage(MESSAGE_TYPE_SYSTEM, "", "[DEBUG] Server Error on adding item.");
    elseif (invCheck == INV_ERROR_SUCCESS) then
        player:SendGameMessage(player, GetWorldMaster(), 25246, MESSAGE_TYPE_SYSTEM_ERROR, ITEM_WANTED_GAUWYN, 1);
    end
end