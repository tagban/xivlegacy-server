--[[

HarvestJudge

Operates the harvesting system for mining, logging, and fishing.

This command runs when the player hits Quarry / Log / Fish (command ids
22002..22004) on a gathering node. The full minigame (aim slider +
strike sweet-spot + remainder HP pool) drives through `callClientFunction`
RPCs against the `HarvestJudge` static actor; that surface is still
client-only, so this script can't be driven headlessly — parse-only
coverage is the current milestone, same as CraftCommand.lua.

2026-04-22: node/drop metadata was lifted out of the old hardcoded
`harvestNodeContainer` / `harvestNodeItems` Lua tables into SQL
(`gamedata_gather_nodes`, `gamedata_gather_node_items`) and is read
through the Rust-side `GetGatherResolver()` global. The drop loop and
HarvestReward path are unchanged; only the data source moved.

Functions:

loadTextData()
    Desc: Loads all gamesheets needed and instantiates a HarvestJudge.
	Params: None

targetCancel()
    Desc: Cancels the player's target.
    Params: None

turnToTarget()
    Desc: Turns to a direction.
    Params: * harvestType           - Harvest command used.  Client script has a _waitForTurning() for Quarry/Harvest/Spearfishing
            * direction             - The pi radian to turn the character towards, server has to calculate the vector between the actors.

openInputWidget()
    Desc: Inits the widget system (call first).
    Params: * harvestType           - Determines which text strings to load based on the harvestType
            * nodeGrade             - The grade of the node.  Retail went up to grade 5.

orderInputWidget()
    Desc: Updates the node HP.
    Params: * nodeRemainder         - Range goes from 0-100
            * unk1                  -
            * harvestType           - Doesn't appear to visually do anything? Script checks against harvest command id

textInputWidget()
    Desc: Sets the result text after a minigame is performed.
    Params: * harvestType           - The harvest command
            * unk1                  - Actor to grab text from?  Set to the harvestJudge so the rest of params function, otherwise widget prints whatever is set here.
            * textId                - Id from the harvestJudge sheet.
            * textIdParam1          - Used to fill in textId details if the sheet requires it, Eg. textId #25 requires an itemId, HQ quality, and yield filled in.
            * textIdParam2
            * textIdParam3
            * commandId             - If textId = nil, client script sets it to 64 and this parameter is assigned to Param1
                                    - Why does this exist?  Setting textId to 64 and using commandId as textIdParam1 does the same job.

askInputWidget()
    Desc: Gets user input after opening a ask widget.  Returns two values, one being the id of the chosen command, and the "currentPower" of the minigame.
    Params: * harvestType           - The harvest command
            * phase                 - The current minigame window to show.  Valid ids 1 & 2.
            * showTutorial          - Shows Tutorial menu option in the window if not = 0.
            * showFishWait          -
            * showFishWaitAndJig    -
            * updateFishHP          -
            * showRareCatalystEffect-

closeInputWidget()
    Desc: Closes the widget system (call last).
    Params: * harvestType           - The harvest command

rangeInputWidget()
    Desc: Unknown, currently errors the client...
    Params: * harvestType
            * phase
            * goodMin
            * goodMax
            * bool


Notes:
            * Aim = Where on the aim gauge the player chose.
            * Remainder = How many attempts you get on the section portion of the minigame
            * Sweetspot = Where you hit on the second portion of the minigame
--]]

minerAnim = {0x14001000, 0x14002000, 0x14003000};

-- Per-harvest-type strike animation set. Only the mining ids are
-- attested (from the ioncannon mining slice); logging/fishing/quarry/
-- botany/spearfish reuse the mining set as a documented fallback until
-- their real PlayAnimation ids are recovered. The minigame RPC sequence
-- itself is type-agnostic — the client's HarvestJudge script branches on
-- `harvestType` internally for the per-discipline visuals — so driving
-- the same server-side loop for every type is correct; only the anim
-- table is a placeholder.
harvestAnimByType = {};

--[[ Mooglebox - Aim
+5  +4  +3  +2  +1   0  -1  -2  -3  -4   -5
 0  10  20  30  40  50  60  70  80  90  100

Sweetspots   1=10  2=30  3=70  4=100 for Mining
Remainder    A=40  B=60  C=70  D=80
--]]

require ("global")

function onEventStarted(player, commandActor, triggerName, arg1, arg2, arg3, arg4, checkedActorId)

    debugMsg = false;

    powerCurrent = 0;
    powerLast = 0;
    powerRange = 10;    -- 'Feels' look a good amount compared to vids/ARR's minigame.

    showTutorial = 0;

    -- Command ids from the 1.23b command sheet: 22002 Mine, 22003 Log,
    -- 22004 Fish. 22006 Quarry, 22007 Harvest and 22008 Spearfish are
    -- retired in 1.23b (no description; HarvestJudge only has the Mining,
    -- Felling and Fishing widgets) but stay accepted here.
    commandMine = 22002;
    commandLog = 22003;
    commandFish = 22004;
    commandQuarry = 22006;
    commandBotany = 22007;   -- "Harvest" discipline.
    commandSpearfish = 22008;

    harvestAnimByType[commandMine] = minerAnim;
    harvestAnimByType[commandLog] = minerAnim;
    harvestAnimByType[commandFish] = minerAnim;
    harvestAnimByType[commandQuarry] = minerAnim;
    harvestAnimByType[commandBotany] = minerAnim;
    harvestAnimByType[commandSpearfish] = minerAnim;

    -- Per-node routing. `GetGatherNodeMetadata(zoneId, uniqueId)` resolves
    -- the CLICKED node's `(harvestNodeId, harvestType)` from its actor
    -- identity.
    --
    -- The command static actor (0xA0F0xxxx) is identical for every
    -- gathering node, so the server-side harvest-command dispatch resolves
    -- the player's current target (the node they struck) and stamps its
    -- `(zoneId, uniqueId)` onto THIS `commandActor` userdata before the
    -- script runs. When the server couldn't resolve a node (no gather
    -- node under the reticle) the fields stay empty/zero and we fall back
    -- to the grade-2 tutorial mining template (1001 / commandMine).
    local nodeUniqueId = commandActor:GetUniqueId();
    local nodeZoneId = commandActor:GetZoneID();

    harvestNodeId = nil;
    harvestType = commandMine;

    if nodeUniqueId ~= nil and nodeUniqueId ~= "" and nodeZoneId ~= nil and nodeZoneId ~= 0 then
        local meta = GetGatherNodeMetadata(nodeZoneId, nodeUniqueId);
        if meta ~= nil then
            harvestNodeId = meta.harvestNodeId;
            harvestType = meta.harvestType;
        end
    end

    -- No gathering point under the target: nothing to mine here.
    if harvestNodeId == nil then
        player:SendGameMessage(player, GetWorldMaster(), 40339, 0x20, 0); -- "There is nothing left to gather at this location."
        player:EndEvent();
        return;
    end

    -- The point decides the minigame, so the command and the class must
    -- match it: a miner who reaches a fishing point with Mine would
    -- otherwise fish there and earn Fisher EXP. Retired commands
    -- (Quarry/Harvest/Spearfish) are folded into Mine/Log/Fish points.
    local usedCommand = (commandActor:GetActorClassId() or 0) % 0x10000;
    local needClass = GATHER_CLASS[harvestType];
    if (GATHER_CLASS[usedCommand] ~= nil and GATHER_CLASS[usedCommand] ~= needClass)
        or (needClass ~= nil and player:GetCurrentClassOrJob() ~= needClass) then
        player:SendMessage(MESSAGE_TYPE_SYSTEM, "", GATHER_WRONG_TOOL[needClass] or GATHER_WRONG_TOOL[39]);
        player:EndEvent();
        return;
    end

    -- Nowhere to put what's gathered (1.0's line for a full bag).
    if player:IsBagFull() then
        player:SendMessage(MESSAGE_TYPE_SYSTEM, "", "Command could not be executed. Your inventory is full.");
        player:EndEvent();
        return;
    end

    local resolver = GetGatherResolver();
    if resolver == nil then
        -- No catalog loaded — abort gracefully so a boot misconfig
        -- doesn't leave the player stuck in the event.
        player:EndEvent();
        return;
    end
    local nodeMeta = resolver:GetNode(harvestNodeId);
    if nodeMeta == nil then
        player:EndEvent();
        return;
    end
    -- A fieldcraft leve's marked point: the visit counts for the leve (at
    -- its first item, or at the end if it gave none; the leve then moves
    -- its marker on).
    levePoint = player:IsLeveGatherPoint(nodeZoneId, nodeUniqueId);
    harvestNode = resolver:BuildAimSlots(harvestNodeId);  -- [1-11] = {itemCatalogId, remainder, sweetspot, maxYield}
    harvestGained = 0;   -- items obtained this visit (EXP is per item kind gathered)
    harvestGrade = nodeMeta.grade or 0;
    harvestAttempts = nodeMeta.attempts or 0;
    local attemptsAtStart = harvestAttempts;
    nodeRemainder = 0;

    strikeAnim = harvestAnimByType[harvestType] or minerAnim;

    worldMaster = GetWorldMaster();
    harvestJudge = GetStaticActor("HarvestJudge");

    -- Fishing needs bait or a lure in the Pack slot (1.0: "You do not have
    -- bait or a lure equipped."). A cast uses one bait; a lure goes only
    -- when a hooked fish breaks away with it.
    tackleId, tackleCount, tackleIsLure = nil, 0, false;
    fishSlot = nil;
    if harvestType == commandFish then
        tackleId, tackleCount, tackleIsLure = player:GetFishingTackle();
        if tackleId == nil then
            -- The window isn't open yet, so the line goes to the log.
            player:SendGameMessage(harvestJudge, FISH_TEXT.noTackle, MESSAGE_TYPE_SYSTEM);
            player:SendMessage(MESSAGE_TYPE_SYSTEM, "", FISH_LOG[FISH_TEXT.noTackle]);
            player:EndEvent();
            return;
        end
    end
    callClientFunction(player, "delegateCommand", harvestJudge, "loadTextData", commandActor);
    --callClientFunction(player, "delegateCommand", harvestJudge, "targetCancel", commandActor);
    --callClientFunction(player, "delegateCommand", harvestJudge, "turnToTarget", commandActor, harvestType, nodeGrade);

    -- No ChangeState(50) here: main state 50 locks the 1.23b client's
    -- movement, and the ChangeState(0) at the end doesn't lift it, so
    -- after the window closed W/A/S/D did nothing until a relog and a
    -- warp froze or hung on Now Loading. The window itself keeps the
    -- player in place while it is open.


    -- The aim/strike minigame RPC sequence is identical across all six
    -- gather disciplines (mine/log/fish/quarry/botany/spearfish) — the
    -- client's HarvestJudge script keys the per-type visuals off
    -- `harvestType` internally, so the server drives one loop for every
    -- type. Before 2026-07 only the mining branch was populated and
    -- log/fish were empty no-ops; the loop now runs for any resolved
    -- harvest type. (Wave 3 content-loop glue.)
    local isValidHarvestType = harvestType == commandMine
        or harvestType == commandLog
        or harvestType == commandFish
        or harvestType == commandQuarry
        or harvestType == commandBotany
        or harvestType == commandSpearfish;

    if isValidHarvestType then
        -- "You prepare to <verb> the <place>. (Grade N)" in its own words per
        -- gathering type (#684): the line and the choice from PREPARE_TEXT.
        local prep = PREPARE_TEXT[harvestType] or PREPARE_TEXT[commandMine];
        player:SendGameMessage(harvestJudge, prep[1], MESSAGE_TYPE_SYSTEM, prep[2], harvestGrade, prep[2]);

        callClientFunction(player, "delegateCommand", harvestJudge, "openInputWidget", commandActor, harvestType, harvestGrade);
        callClientFunction(player, "delegateCommand", harvestJudge, "orderInputWidget", commandActor, nodeRemainder, nil, harvestType);
        callClientFunction(player, "delegateCommand", harvestJudge, "textInputWidget", commandActor, harvestType, harvestJudge, nil, 0, 0, 0, 0);



        local windowClosed = false;
        while harvestAttempts > 0 do

            -- "Aim", 0 = Top of bar, 100 = Bottom.
            menuResult, sliderPhase, unk3 = callClientFunction(player, "delegateCommand", harvestJudge, "askInputWidget", commandActor, harvestType, 1, showTutorial, false, false, nil, false);
            if debugMsg then player:SendMessage(0x20, "", "menuResult: "..tostring(menuResult).." sliderPhase: "..tostring(sliderPhase).." Unk: "..tostring(unk3)); end

            local ui = HARVEST_UI[harvestType] or HARVEST_UI[commandMine];

            if menuResult == ui.begin then     -- Begin (Aim / pick a depth).

                local aimSlot = math.floor((sliderPhase or 0) / 10) + 1; -- Thanks LUA index = 1

                local nodeDetails = NearestAimSlot(harvestNode, aimSlot);
                if harvestType == commandFish then
                    if tackleCount <= 0 then
                        -- The last bait or lure went on an earlier cast.
                        FishText(player, commandActor, FISH_TEXT.noTackle);
                        break;
                    end
                    -- The cast uses one bait.
                    if not tackleIsLure then
                        UseTackle(player);
                        if tackleCount <= 0 then
                            FishText(player, commandActor, FISH_TEXT.outOfBait);
                        end
                    end
                    -- Fish bite only on tackle they take: the depth's fish
                    -- if it takes this tackle, else the nearest that does.
                    fishSlot = FishAimSlot(harvestNode, aimSlot, tackleId, resolver);
                    if fishSlot == nil then
                        FishText(player, commandActor, FISH_TEXT.nothingBites);
                        local wanted = nodeDetails ~= nil and resolver:GetFishTackle(nodeDetails[1]) or {};
                        if wanted[1] ~= nil then
                            FishText(player, commandActor, FISH_TEXT.bitingOn, wanted[1]);
                        end
                        harvestAttempts = harvestAttempts - 1;
                        if harvestAttempts > 0 then
                            player:SendGameMessage(player, worldMaster, 40344, 0x20, harvestAttempts);
                        else
                            player:SendGameMessage(player, worldMaster, 40339, 0x20, harvestAttempts);
                        end
                        goto nextCast;
                    end
                    nodeDetails = fishSlot;
                    FishText(player, commandActor, FISH_TEXT.lineSinks);
                end
                local nodeItem = nodeDetails[1];
                local nodeRemainder = nodeDetails[2];
                local nodeSweetspot = nodeDetails[3];
                local nodeYield = nodeDetails[4];
                local isFirstSwing = true;
                -- Fishing: Wait until a fish bites (1-3 waits), then Jig.
                local fishWaits, fishBite = 0, math.random(1, 3);

                local sweetspotDifference;
                local sweetspotDifferencePrevious;

                if debugMsg then
                    player:SendMessage(0x20, "", "aimSlot: "..(aimSlot).."   itemId:"..tostring(nodeDetails[1]).." remainder: "..tostring(nodeDetails[2]));
                end


                player:SendGameMessage(harvestJudge, 36, MESSAGE_TYPE_SYSTEM); -- "You set your sights on an area."



                callClientFunction(player, "delegateCommand", harvestJudge, "orderInputWidget", commandActor, nodeRemainder, nil, harvestType);

                while true do
                    callClientFunction(player, "delegateCommand", harvestJudge, "textInputWidget", commandActor, harvestType, harvestJudge, nil, 0, 0, 0, 0);

                    -- "Strike" 0 = Empty, 100 = Filled.   Mooglebox sweespots are 1=10, 2=30, 3=70, 4=100 for Mining
                    -- The two flags pick the buttons (HarvestJudge askInputWidget): fishing offers
                    -- Wait alone (true, false) until a bite, then Wait and Jig (true, true).
                    local canWait, canJig = false, false;
                    if harvestType == commandFish then
                        canWait, canJig = true, fishWaits >= fishBite;
                    end
                    chosenCommand, powerCurrent = callClientFunction(player, "delegateCommand", harvestJudge, "askInputWidget", commandActor, harvestType, 2, showTutorial, canWait, canJig, nil, false); -- Strike

                    if debugMsg then player:SendMessage(0x20, "", tostring(chosenCommand).." Power: "..tostring(powerCurrent)); end

                    -- The window closed on the client (Escape): no answer will come.
                    if chosenCommand == nil then
                        windowClosed = true;
                        break;
                    end


                    if chosenCommand == ui.cancel then      -- Cancel.
                        harvestAttempts = harvestAttempts - 1;

                        if harvestAttempts > 0 then
                            -- You can make # more gathering attempts.
                            player:SendGameMessage(player, worldMaster, 40344, 0x20, harvestAttempts);
                        else
                            -- There is nothing left to gather at this location.
                            player:SendGameMessage(player, worldMaster, 40339, 0x20, harvestAttempts);
                        end
                        break;

                    elseif ui.wait ~= nil and chosenCommand == ui.wait then  -- Fishing: let the line sit.
                        if fishWaits < fishBite then
                            fishWaits = fishWaits + 1;
                            if fishWaits >= fishBite then
                                -- Something bites: Jig is offered next.
                                callClientFunction(player, "delegateCommand", harvestJudge, "textInputWidget", commandActor, harvestType, harvestJudge, 45);
                                player:SendGameMessage(harvestJudge, 45, MESSAGE_TYPE_SYSTEM);
                            else
                                callClientFunction(player, "delegateCommand", harvestJudge, "textInputWidget", commandActor, harvestType, harvestJudge, 42);
                                player:SendGameMessage(harvestJudge, 42, MESSAGE_TYPE_SYSTEM);
                            end
                        elseif math.random(1, 2) == 1 then
                            -- Waiting on a bite can lose the fish.
                            fishWaits, fishBite = 0, math.random(1, 3);
                            FishText(player, commandActor, FISH_TEXT.gotAway);
                            -- A fish that breaks away can take the lure with it;
                            -- the line is then empty and the cast is over.
                            if tackleIsLure and math.random(1, LURE_LOSS_ODDS) == 1 then
                                UseTackle(player);
                                FishText(player, commandActor, FISH_TEXT.lureLost);
                                harvestAttempts = harvestAttempts - 1;
                                if harvestAttempts > 0 then
                                    player:SendGameMessage(player, worldMaster, 40344, 0x20, harvestAttempts);
                                else
                                    player:SendGameMessage(player, worldMaster, 40339, 0x20, harvestAttempts);
                                end
                                break;
                            end
                        end

                    elseif chosenCommand == ui.strike then  -- Strike / Chop / Jig.


                        nodeRemainder = nodeRemainder - 20;
                        if nodeRemainder < 0 then
                            nodeRemainder = 0;
                        end

                        callClientFunction(player, "delegateCommand", harvestJudge, "textInputWidget", commandActor, harvestType, harvestJudge, nil, 0, 0, 0, 0);

                        player:PlayAnimation(strikeAnim[math.random(1,3)]);
                        wait(2);
                        sweetspotDifference = math.abs(powerCurrent - nodeSweetspot);


                        if powerRange >= sweetspotDifference then
                            callClientFunction(player, "delegateCommand", harvestJudge, "orderInputWidget", commandActor, nodeRemainder, false, harvestType);

                            -- "You obtain <yield> <item> <quality>"
                            callClientFunction(player, "delegateCommand", harvestJudge, "textInputWidget", commandActor, harvestType, harvestJudge, 25, nodeItem, 0, nodeYield, 0);

                            player:SendGameMessage(player, worldMaster, 40301, MESSAGE_TYPE_SYSTEM, player, nodeItem, nodeYield); -- TODO: Refer to caps to see wtf is going on here


                            HarvestReward(player, nodeItem, nodeYield);
                            harvestGained = harvestGained + 1;
                            -- a fieldcraft leve's point counts with its first
                            -- item (the items, for a procure leve), so the
                            -- tracker moves on while the window is still open
                            if levePoint then
                                player:LeveGatherVisit(nodeZoneId, nodeUniqueId, nodeYield);
                                levePoint = false;
                            end
                            GatherExp(player, harvestType, harvestGrade);
                            nodeRemainder = 0;
                        else
                            if isFirstSwing then
                                if sweetspotDifference < 19 then  -- TODO: TWEAK THESE, likely need to be larger
                                    callClientFunction(player, "delegateCommand", harvestJudge, "textInputWidget", commandActor, harvestType, harvestJudge, 45);
                                    player:SendGameMessage(harvestJudge, 45, MESSAGE_TYPE_SYSTEM); -- "You feel something promising."
                                elseif sweetspotDifference > 20 then
                                    callClientFunction(player, "delegateCommand", harvestJudge, "textInputWidget", commandActor, harvestType, harvestJudge, 42);
                                    player:SendGameMessage(harvestJudge, 42, MESSAGE_TYPE_SYSTEM); -- "You feel nothing promising."
                                end
                            else
                                if sweetspotDifference > sweetspotDifferencePrevious then
                                    callClientFunction(player, "delegateCommand", harvestJudge, "textInputWidget", commandActor, harvestType, harvestJudge, 43);
                                    player:SendGameMessage(harvestJudge, 43, MESSAGE_TYPE_SYSTEM); -- "You are getting farther from the mark."

                                elseif  sweetspotDifference < sweetspotDifferencePrevious then
                                    callClientFunction(player, "delegateCommand", harvestJudge, "textInputWidget", commandActor, harvestType, harvestJudge, 44);
                                    player:SendGameMessage(harvestJudge, 44, MESSAGE_TYPE_SYSTEM); -- "You are getting closer to the mark."
                                else
                                    callClientFunction(player, "delegateCommand", harvestJudge, "textInputWidget", commandActor, harvestType, harvestJudge, 42);
                                    player:SendGameMessage(harvestJudge, 42, MESSAGE_TYPE_SYSTEM); -- "You feel nothing promising."
                                end
                            end
                        end

                        if not isFirstSwing then
                            powerLast = powerCurrent;
                        end;

                        callClientFunction(player, "delegateCommand", harvestJudge, "orderInputWidget", commandActor, nodeRemainder, false, harvestType);


                        if nodeRemainder == 0 then
                            harvestAttempts = harvestAttempts - 1;

                            if harvestAttempts > 0 then
                                -- You can make # more gathering attempts.
                                player:SendGameMessage(player, worldMaster, 40344, 0x20, harvestAttempts);
                            else
                                -- There is nothing left to gather at this location.
                                player:ChangeMusic(101);
                                player:SendGameMessage(player, worldMaster, 40339, 0x20, harvestAttempts);
                            end

                            wait(2);
                            break;
                        end


                        if isFirstSwing and debugMsg then player:SendMessage(0x20, "", "First swing"); end

                        isFirstSwing = false;
                        sweetspotDifferencePrevious = sweetspotDifference;

                    elseif chosenCommand == 22710 then -- "Strike" Tutorial.
                        SendTutorial(player, harvestJudge, 2);
                    end

                end

            elseif menuResult == ui.cancel then -- Cancel.
                break;
            elseif menuResult == 22710 then -- "Aim" Tutorial.
                SendTutorial(player, harvestJudge, 1);
            else
                -- The window closed on the client (Escape): asking again would
                -- loop forever and keep the player from gathering anywhere.
                break;
            end
            if windowClosed then
                break;
            end
            ::nextCast::
        end

    end

    player:SendGameMessage(harvestJudge, 31, MESSAGE_TYPE_SYSTEM);


    if levePoint and harvestAttempts < attemptsAtStart then
        -- worked without an item: the point still counts for a locate leve
        player:LeveGatherVisit(nodeZoneId, nodeUniqueId, 0);
    elseif harvestAttempts == 0 then
        player:SendGameMessage(player, worldMaster, 40310, 0x20); -- "The deposit has been exhausted."
        -- The point leaves only this gatherer's world and comes back for
        -- them later; everyone else still sees it and can gather there.
        if nodeUniqueId ~= nil and nodeUniqueId ~= "" then
            player:RestGatherNodeForMe(nodeZoneId, nodeUniqueId, NODE_REST_SECONDS);
        end
    end

	callClientFunction(player, "delegateCommand", harvestJudge, "closeInputWidget", commandActor, harvestType);


    player:ChangeState(0);
	player:EndEvent();

end


-- Seconds a picked-clean point stays away (our choice; no 1.0 number found).
NODE_REST_SECONDS = 300;

-- Widget command ids per gathering command (1.23b command sheet): what the
-- Aim/Strike window returns for Begin, the strike action, Cancel and (fishing) Wait.
HARVEST_UI = {
    [22002] = {begin = 22701, cancel = 22702, strike = 22703},          -- Mine
    [22003] = {begin = 22704, strike = 22705, cancel = 22706},          -- Log (Chop)
    -- Fishing's Aim button is Wait (22711: cast at the chosen depth); 22707 is unused by 1.23b.
    [22004] = {begin = 22711, strike = 22708, cancel = 22709, wait = 22711}, -- Fish (Jig)
};

-- The opening line per gathering command, from the HarvestJudge sheet
-- (client data/03/A2/08/2D): {line, choice}. Line 26 is "You prepare to
-- {mine|log|cast into} the {mineral deposit|mature tree|fishable waters}.
-- (Grade N)" and line 27 is "You {quarry|harvest|spearfish} the {rocky
-- outcrop|lush vegetation|shallow waters}. (Grade N)". The choice picks the
-- words: the first parameter picks the place, the third the verb, and the
-- second is the grade, so the choice goes in both the first and third.
PREPARE_TEXT = {
    [22002] = {26, 1},  -- Mine
    [22003] = {26, 2},  -- Log
    [22004] = {26, 3},  -- Fish
    [22006] = {27, 1},  -- Quarry
    [22007] = {27, 2},  -- Harvest
    [22008] = {27, 3},  -- Spearfish
};

-- Fishing lines of the HarvestJudge sheet (client data/03/A2/08/2D).
FISH_TEXT = {
    noTackle = 28,      -- "You do not have bait or a lure equipped."
    nothingBites = 34,  -- "Nothing bites."
    gotAway = 35,       -- "The fish got away."
    lineSinks = 37,     -- "Your line sinks to the desired depth."
    outOfBait = 58,     -- "You are out of bait."
    lureLost = 59,      -- "Your lure is lost."
    bitingOn = 75,      -- "The fish seem to be biting on <item>."
};

-- Lines that also go to the log: the HarvestJudge sheet lines show only
-- in the fishing window, and these change what the player has on them.
FISH_LOG = {
    [28] = "You do not have bait or a lure equipped.",
    [58] = "You are out of bait.",
    [59] = "Your lure is lost.",
};

-- Show a fishing line in the window (and the log, for FISH_LOG lines).
-- `item` fills the line's item, for "The fish seem to be biting on <item>."
function FishText(player, commandActor, id, item)
    callClientFunction(player, "delegateCommand", harvestJudge, "textInputWidget", commandActor, harvestType, harvestJudge, id, item or 0, 0, 0, 0);
    player:SendGameMessage(harvestJudge, id, MESSAGE_TYPE_SYSTEM);
    if FISH_LOG[id] ~= nil then
        player:SendMessage(MESSAGE_TYPE_SYSTEM, "", FISH_LOG[id]);
    end
end

-- One fish in this many that breaks away takes the lure (our number: no
-- 1.0 rate was recorded).
LURE_LOSS_ODDS = 3;

-- Take one bait (or the lost lure) off the Pack slot stack.
function UseTackle(player)
    player:UseFishingTackle(tackleId);
    tackleCount = tackleCount - 1;
end

-- The aim slot a cast lands on with this tackle: the chosen depth's fish if
-- it takes the tackle, else the nearest depth whose fish does (a fish with
-- no recorded tackle takes anything). nil when nothing in the pool takes it.
function FishAimSlot(slots, aimSlot, tackle, resolver)
    for d = 0, 10 do
        for _, i in ipairs({aimSlot - d, aimSlot + d}) do
            local s = slots[i];
            if s ~= nil and s[1] ~= nil and s[1] ~= 0
                and (resolver == nil or tackle == nil or resolver:FishBitesOn(s[1], tackle)) then
                return s;
            end
        end
    end
    return nil;
end

-- Class that gathers each command's points.
GATHER_CLASS = {[22002] = 39, [22006] = 39, [22003] = 40, [22007] = 40, [22004] = 41, [22008] = 41};

-- Said when the point needs another class's tool (our text: no 1.23b
-- sheet line found for it).
GATHER_WRONG_TOOL = {
    [39] = "You need a pickaxe in hand to mine here.",
    [40] = "You need a hatchet in hand to log here.",
    [41] = "You need a fishing rod in hand to fish here.",
};

-- An aim spot with nothing in it gives what lies nearest to it.
function NearestAimSlot(slots, aimSlot)
    for d = 0, 10 do
        for _, i in ipairs({aimSlot - d, aimSlot + d}) do
            local s = slots[i];
            if s ~= nil and s[1] ~= nil and s[1] ~= 0 then
                return s;
            end
        end
    end
    return slots[aimSlot];
end

-- EXP for one item gathered: grows with the point's grade (our choice:
-- 1.0 gathering EXP numbers weren't recorded).
function GatherExp(player, harvestType, grade)
    local classId = GATHER_CLASS[harvestType];
    if classId == nil then
        return;
    end
    player:AddExp(40 + 60 * math.max(grade, 1), classId, 0);
end

function SendTutorial(player, harvestJudge, id)

    if id == 1 then
        player:SendGameMessage(harvestJudge, 1, MESSAGE_TYPE_SYSTEM);
        wait(3);
        player:SendGameMessage(harvestJudge, 4, MESSAGE_TYPE_SYSTEM);
    elseif id == 2 then
        player:SendGameMessage(harvestJudge, 7, MESSAGE_TYPE_SYSTEM);
        wait(3);
        player:SendGameMessage(harvestJudge, 10, MESSAGE_TYPE_SYSTEM);
        wait(3);
        player:SendGameMessage(harvestJudge, 13, MESSAGE_TYPE_SYSTEM);
        wait(3);
        player:SendGameMessage(harvestJudge, 16, MESSAGE_TYPE_SYSTEM);
    end

end

function HarvestReward(player, item, qty)

    -- `GetItemPackage(INVENTORY_NORMAL):AddItem(item, qty)` enqueues a
    -- `LuaCommand::AddItem` that the processor drains through
    -- `runtime::quest_apply::apply_add_item` → `Database::add_harvest_item`.
    -- The player picks up the new stack on the next inventory resync;
    -- the retail 1.x client keeps the minigame's textInputWidget open
    -- while that happens, so the in-session feedback is from the
    -- `textInputWidget(25, ...)` call the caller just made.
    player:GetItemPackage(INVENTORY_NORMAL):AddItem(item, qty);

end
