--[[

Grand Company Seal Helper Functions

--]]
require("global");

local companySeal = {1000201, 1000202, 1000203}; -- Storm, Serpent, Flame
local rankSealCap = {
    [0] = 0,         -- None   
    [11] = 10000,    -- Private Third Class   
    [13] = 15000,    -- Private Second Class
    [15] = 20000,    -- Private First Class
    [17] = 25000,    -- Corporal
    [21] = 30000,    -- Sergeant Third Class
    [23] = 35000,    -- Sergeant Second Class
    [25] = 40000,    -- Sergeant First Class
    [27] = 45000,    -- Chief Sergeant
    [31] = 50000,    -- Second Lieutenant
    [33] = 50000,    -- First Lieutenant
    [35] = 50000,    -- Captain
    [41] = 60000,    -- Second Commander
    [43] = 60000,    -- First Commander
    [45] = 60000,    -- High Commander
    [51] = 70000,    -- Rear Marshal
    [53] = 70000,    -- Vice Marshal
    [55] = 70000,    -- Marshal
    [57] = 70000,    -- Grand Marshal
    [100] = 100000,  -- Champion
    [111] = 0,       -- Chief Admiral/Elder Seedseer/General
    [127] = 10000    -- Recruit
}
       
function GetGCSeals(player, company)
    company = tonumber(company);
    
    if company ~= nil and company > 0 and company < 4 then
        return player:GetItemPackage(INVENTORY_CURRENCY):GetItemQuantity(companySeal[tonumber(company)]);
    else
        return -1;
    end
end

function AddGCSeals(player, company, amount)
    amount = tonumber(amount);
    company = tonumber(company);   
    
    local gcRank = {player.gcRankLimsa, player.gcRankGridania, player.gcRankUldah};
    local currentAmount = GetGCSeals(player, company);
    local maxAmount = rankSealCap[gcRank[company]];  

    if currentAmount ~= -1 then
        if amount then
            if currentAmount + amount <= maxAmount then
               invCheck = player:GetItemPackage(INVENTORY_CURRENCY):AddItem(companySeal[company], amount, 1);
                if invCheck == INV_ERROR_SUCCESS then
                    return INV_ERROR_SUCCESS;
                end
            else
               return INV_ERROR_FULL;
            end
        end  
    else
        return INV_ERROR_SYSTEM_ERROR;
    end
end
--[[

Grand Company standing.

1 = Maelstrom (Limsa), 2 = Order of the Twin Adder (Gridania), 3 = Immortal
Flames (Ul'dah). A recruit has finished the company's Com0x2 (interim
enlistment, open to members of the other companies' recruit programs too);
a sworn member has taken the company's oath (Com0x7) and holds a rank from
Private Third Class (11) up. Swearing to one company ends the recruit
standing with the others.

--]]

GC_TEST_QUEST    = {111401, 111601, 111801}; -- Com0x1, the officer's test
GC_RECRUIT_QUEST = {111402, 111602, 111802}; -- Com0x2, interim enlistment
GC_OATH_QUEST    = {111407, 111607, 111807}; -- Com0x7, official enlistment

function GetGCRank(player, company)
    return ({player.gcRankLimsa, player.gcRankGridania, player.gcRankUldah})[company] or 0;
end

-- The company the player is sworn to, or 0.
function GetSwornGC(player)
    local gc = player.gcCurrent;
    local rank = GetGCRank(player, gc);
    if (gc ~= nil and gc >= 1 and gc <= 3 and rank >= 11 and rank < 127) then
        return gc;
    end
    return 0;
end

function IsGCRecruit(player, company)
    local sworn = GetSwornGC(player);
    return (sworn == 0 or sworn == company) and player:IsQuestCompleted(GC_RECRUIT_QUEST[company]);
end

-- A member of the officer's company: the promotion menu (eventTalkJoined on
-- the officer's own client script). PopulaceCompanyOfficer.lua plays it on a
-- plain talk; the promotion gates Gc?701/Gc?702 play it after their
-- below-rank hint, since a quest on offer takes the officer's talk.
function GCOfficerPromotionTalk(player, playerGC)
    local playerGCSeal = 1000200 + playerGC;
    -- Pull the player's current rank from the snapshot rather than
    -- the upstream Meteor hardcode. `playerGCRanks[playerGC]` resolves
    -- to the right per-GC rank field so the same script works for
    -- Maelstrom / Twin Adder / Immortal Flames officers.
    local playerGCRanks = { player.gcRankLimsa, player.gcRankGridania, player.gcRankUldah };
    local playerCurrentRank = playerGCRanks[playerGC] or 0;
    local playerNextRank = GetNextGCRank(playerCurrentRank);
    local playerRankUpCost = GetGCPromotionCost(playerCurrentRank);
    local currentRankCap = 31; -- Second Lieutenant (1.23b cap)

    if playerNextRank ~= 0 and playerCurrentRank < currentRankCap then
        if player:GetItemPackage(INVENTORY_CURRENCY):HasItem(playerGCSeal, playerRankUpCost) then
            -- Show Promotion window, allow paying
            local choice = callClientFunction(player, "eventTalkJoined", playerCurrentRank, playerNextRank, true, true);

            -- If promotion accepted
            if choice == 1 then
                callClientFunction(player, "eventDoRankUp", playerNextRank, playerNextRank);
                -- Apply the promotion server-side: spend the seal
                -- cost and bump the per-GC rank atomically. The
                -- processor re-validates every precondition
                -- (enrollment, cap, balance) so a desynced
                -- script-side check can't promote past what the
                -- player actually qualifies for.
                player:PromoteGC(playerGC);
            end

        else
            -- Show Promotion window, show dialog you can't afford promotion
            callClientFunction(player, "eventTalkJoined", playerCurrentRank, playerNextRank, false, true);
        end
    else
        callClientFunction(player, "eventTalkJoined", playerCurrentRank, playerNextRank);
    end

    callClientFunction(player, "eventTalkJoinedOnly");
end
