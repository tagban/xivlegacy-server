--[[

PopulaceGuildShop Script

In 1.20, the devs removed Guild Marks as acquirable.  In 1.21, this class was set up to allow exchanging them for 
a variety of materia/crystals/gil, as well as refunding traits purchased with marks.  Traits used to be purchased
to slot in, where-as with late-XIV they are just automatically unlocked once the appropriate level is met.

Functions:

cashbackTalkCommand(arg1 through arg10)             -- Dialog for refunding purchased skills prior to Job update.  Args are xtx_command values for command names.
cashbackTalk(nil, refundAmount, arg3 through arg10) -- Dialog for refunding treaties to guild marks.  Arg3 through 10 use xtx_itemName values.
selectMode(nil, npcId, isShowExchange, guildCurrency, unk) -- Menus for exchanging leftover marks, undoing class points, and learning about guild.  Unk seems related to point resetting

maskShopListIndex(shopPack?, isSomething)           -- Presumably hides an item in the shop list.  Needs to be called after openShopBuy or errors client.
guildExplain(npcId, player)                         -- Guild Mark tutorial dialog.  selectMode calls this on its own

--]]

require ("global")
require ("shop")
require ("shopgoods")

function init(npc)
    return false, false, 0, 0;  
end

guildShopInfo = { -- [actor id] = { saySheetId, guildmarkCurrency }
[1000157] = {9,  1000103}, -- Marauder, S'raemha
[1000158] = {24, 1000120}, -- Culinarian, Noline
[1000162] = {18, 1000114}, -- Blacksmith, Qhas Chalahko
[1000164] = {16, 1000123}, -- Fishermen, Faucillien 
[1000459] = {21, 1000117}, -- Leatherworker, Gallia
[1000460] = {13, 1000111}, -- Conjurer, Hetzkin
[1000461] = {15, 1000122}, -- Botanist, Kipopo
[1000462] = {11, 1000107}, -- Lancer, Clarembald
[1000464] = {10, 1000106}, -- Archer, Cassandra
[1000466] = {17, 1000113}, -- Carpenter, Frances
[1000631] = {8,  1000102}, -- Gladiator, Coynach
[1000632] = {7,  1000101}, -- Pugilist, Moruith
[1000633] = {12, 1000110}, -- Thaumaturge, Nyunoeya
[1000634] = {23, 1000119}, -- Alchemist, Kylene
[1000635] = {20, 1000116}, -- Goldsmith, Hnaufrid
[1000636] = {22, 1000118}, -- Weaver, Lafla Morfla
[1000637] = {14, 1000121}, -- Miner, Shilgen
[1001461] = {19, 1000115}, -- Armorer, Notrelchamps
}



function onEventStarted(player, npc)

    local npcId = npc:GetActorClassId();
    local saySheetId = guildShopInfo[npcId][1];
    local shopCurrency = guildShopInfo[npcId][2];
    local gilCurrency = 1000001;
    local keepersHymn = 3020410;
    local shopPack = 0;
    
    callClientFunction(player, "welcomeTalk", nil, saySheetId, player);

    while (true) do 
        local choice = callClientFunction(player, "selectMode", nil, npcId, true, shopCurrency, 100);

        if (choice == 3) then       -- Undo Point Allotment
            -- The client checked for a Keeper's Hymn and asked twice
            -- before sending 3: take the hymn and clear the current
            -- class's points so they can be spent again (#796).
            local bag = player:GetItemPackage(INVENTORY_NORMAL);
            if (bag:HasItem(keepersHymn)) then
                bag:RemoveItem(keepersHymn, 1);
                player:ResetBonusPoints();
            end
        elseif (choice == 4) then   -- Leave menu selected
            player:EndEvent();
            break;
        elseif (choice == nil) then -- Escape key hit to leave menu
            player:EndEvent();
            break
        elseif (choice >= 102 and choice <= 120) then -- Exchange marks for Materia
            shopPack = choice + 18;     -- Index offset
            if (choice == 119) then     
                shopPack = shopPack + 1;
            elseif (choice == 120) then  -- Exchange marks for Crystals
                shopPack = 144;
            end;
            processGuildShop(player, shopPack, shopCurrency);
            if (shopPack == 144) then
                tradeInShards(player, shopCurrency);
            end
        elseif (choice == 121) then -- Exchange marks for Gil.  1 mark = 4 gil
            local markAmount = player:GetItemPackage(INVENTORY_CURRENCY):GetItemQuantity(shopCurrency);
            purchaseItem(player, INVENTORY_CURRENCY, gilCurrency, markAmount*4, 1, markAmount, shopCurrency);
            
        end
    end
    
    player:EndEvent()
end



function processGuildShop(player, choice, currency)

        callClientFunction(player, "openShopBuy", player, choice, currency);
        --callClientFunction(player, "maskShopListIndex", 137, true);

        while (true) do     
            buyResult, quantity = callClientFunction(player, "selectShopBuy", player);
            
            if (buyResult == 0 or buyResult == nil) then
                callClientFunction(player, "closeShopBuy", player);                 
                break;
            else 
                exchangeGuildMarks(player, choice, buyResult, quantity, currency);
            end
        end     
end

-- Shards and crystals (shop pack 144: 1000003-1000020) live in the currency
-- bag; materia goes to the normal bag.
function guildGoodsPackage(itemId)
    if (itemId >= 1000003 and itemId <= 1000020) then
        return INVENTORY_CURRENCY;
    end
    return INVENTORY_NORMAL;
end

-- Trades marks for row `row` (1-based, as selectShopBuy returns it) of a
-- guild exchange pack: shopGoods keys run pack*1000 + row.
function exchangeGuildMarks(player, shopPack, row, quantity, currency)
    local goods = shopGoods[shopPack * 1000 + row];
    quantity = quantity or 1;
    if (goods == nil or goods.item == 0) then
        player:SendMessage(0x20, "", "[ERROR] No shop data for slot " .. (shopPack * 1000 + row));
        return;
    end
    purchaseItem(player, guildGoodsPackage(goods.item), goods.item, quantity, 1, goods.price * quantity, currency);
end

-- Shard trade-in (#568, not in 1.23b): after the crystal list closes, the
-- counter opens the client's own sell window (ShopBaseClass, which the guild
-- counter inherits) and pays [guild_marks] shard_trade_in marks per shard.
-- Off when the setting is 0 (retail).
--
-- The window's price confirm (informSellPrice -> setPrice) never shows on
-- this client, so a pick is the trade: each Return on a shard in the
-- Crystals tab trades the quantity the window reports (one) at once, and
-- the window stays open for the next pick. Escape closes it.
SHARD_FIRST = 1000003; -- Fire Shard; the six shards run 1000003-1000008
SHARD_LAST = 1000008;
SELL_TAB_CRYSTALS = 100; -- the sell window's Crystals tab (server bag 99)

function isShard(itemId)
    return itemId ~= nil and itemId >= SHARD_FIRST and itemId <= SHARD_LAST;
end

function tradeInShards(player, currency)
    local perShard = (ShardTradeInMarks ~= nil) and ShardTradeInMarks() or 0;
    if (perShard <= 0) then
        return;
    end
    player:SendMessage(MESSAGE_TYPE_SYSTEM, "", string.format(
        "Pick a shard on the Crystals tab to trade it in for %d guild marks. Press Escape when done.", perShard));
    -- The bag view a script sees is read once when the event starts, so
    -- count what this visit has traded to keep a stack from paying twice.
    local traded = {};
    callClientFunction(player, "openShopSell", player);
    while (true) do
        local item, quantity, state, package, slot = callClientFunction(player, "selectShopSell", player);
        if (item == nil) then
            break;
        elseif (state == 1) then
            local left = 0;
            local pkg = (package == SELL_TAB_CRYSTALS) and INVENTORY_CURRENCY or INVENTORY_NORMAL;
            local owned = (slot ~= nil) and player:GetItemPackage(pkg):GetItemAtSlot(slot - 1) or nil;
            if (owned == nil and pkg == INVENTORY_CURRENCY) then
                -- A stack new since the visit began (bought from the list
                -- just now): the event's bag view does not have it yet.
                player:SendMessage(MESSAGE_TYPE_SYSTEM, "", "Speak to the counter again to trade in shards you just bought.");
            elseif (owned == nil or not isShard(owned.itemId)) then
                player:SendMessage(MESSAGE_TYPE_SYSTEM, "", "Only crystal shards can be traded in for guild marks.");
            else
                left = player:GetItemPackage(pkg):GetItemQuantity(owned.itemId) - (traded[owned.itemId] or 0);
                quantity = math.min(math.max(quantity or 1, 1), left);
            end
            if (owned ~= nil and isShard(owned.itemId) and quantity > 0) then
                local marks = perShard * quantity;
                -- The marks first: the shards go only once they were
                -- taken (#932).
                if (player:GetItemPackage(INVENTORY_CURRENCY):AddItem(currency, marks) ~= INV_ERROR_SUCCESS) then
                    player:SendMessage(MESSAGE_TYPE_SYSTEM, "", "The trade didn't go through. Your shards are still yours.");
                    break;
                end
                traded[owned.itemId] = (traded[owned.itemId] or 0) + quantity;
                player:GetItemPackage(pkg):RemoveItem(owned.itemId, quantity);
                -- A plain line. Game message 25071 ("You trade...") shows
                -- with the World Master as owner (monsterpoints.lua), but
                -- its parameter order is only seen there with one item
                -- received; many marks are untested.
                player:SendMessage(MESSAGE_TYPE_SYSTEM, "", string.format(
                    "You trade %d shard%s for %d guild marks.", quantity, quantity == 1 and "" or "s", marks));
                if (quantity >= left) then
                    -- The stack is gone and the client renumbers the bag,
                    -- which the event's bag view would not follow. End the
                    -- visit; a new one reads the bag afresh.
                    player:SendMessage(MESSAGE_TYPE_SYSTEM, "", "That stack is used up. Speak to the counter again to trade more.");
                    break;
                end
            end
        end
    end
    callClientFunction(player, "closeShopSell", player);
end
