--[[

Shop Buy/Sell Functions

--]]

-- What each shop visit expects to have left, by currency, after its last
-- buy. The bag an event reads is fresh on each client reply since #678, but
-- a script may still get the view the event started with (and RemoveItem
-- only takes what is there), so a buy checks the lower of the bag it sees
-- and what the visit expects. Adding the visit's spending to the price, as
-- this used to, counted every earlier buy twice once the bag was fresh
-- (#789). Keyed weakly by the visit's player object, so a new visit starts
-- from the bag.
local leftThisVisit = setmetatable({}, { __mode = "k" });

function purchaseItem(player, location, itemId, quantity, quality, price, currency)
    
    local worldMaster = GetWorldMaster();          
    local invCheck = -1;
    local left = leftThisVisit[player] or {};
    leftThisVisit[player] = left;

    -- Gil prices follow the host's [economy] shop_price_percent (retail 100).
    -- (ShopBuyPrice is the map server's; bare test harnesses lack it.)
    if (currency == 1000001 and itemId ~= 1000001 and ShopBuyPrice ~= nil) then
        price = ShopBuyPrice(itemId, price, quantity);
    end

    local balance = player:GetItemPackage(INVENTORY_CURRENCY):GetItemQuantity(currency);
    if (left[currency] ~= nil and left[currency] < balance) then
        balance = left[currency];
    end

    if (balance >= price) then
        invCheck = player:GetItemPackage(location):AddItem(itemId, quantity, quality); 
    
        if (invCheck == INV_ERROR_FULL) then
            -- Your inventory is full. A World Master text, so the player
            -- can't be its owner (the client would show nothing).
            player:SendGameMessage(worldMaster, 60022, MESSAGE_TYPE_SYSTEM);
        elseif (invCheck == INV_ERROR_ALREADY_HAS_UNIQUE) then
            -- You cannot have more than one <itemId> <quality> in your possession at any given time.
            player:SendGameMessage(player, worldMaster, 40279, MESSAGE_TYPE_SYSTEM, itemId, quality);
        elseif (invCheck == INV_ERROR_SYSTEM_ERROR) then
            player:SendMessage(0x20, "", "[DEBUG] Server Error on adding item.");
        elseif (invCheck == INV_ERROR_SUCCESS) then
            player:GetItemPackage(INVENTORY_CURRENCY):RemoveItem(currency, price);
            left[currency] = balance - price;
            
            if (currency == 1000001) then  -- If Gil
                -- You purchase <quantity> <itemId> <quality> for <price> gil.
                player:SendGameMessage(player, worldMaster, 25061, MESSAGE_TYPE_SYSTEM, itemId, quality, quantity, price); 
            
            elseif (currency == 1000201 or currency == 1000202 or currency == 1000203) then  -- If Grand Company seal
                -- You exchange <quantity> <GC seals> for <quantity> <itemId> <quality>.
                player:SendGameMessage(player, worldMaster, 25275, MESSAGE_TYPE_SYSTEM, itemId, quality, quantity, price, player.gcCurrent);
                
            elseif (currency >= 1000101 and currency <= 1000123) then -- If Guild mark
                -- You trade <quantity> <itemId> <quality> for <quantity> <itemId> <quality>.
                player:SendGameMessage(player, GetWorldMaster(), 25071, MESSAGE_TYPE_SYSTEM, currency, 1, itemId, 1, price, quantity);
            end 
        end
    else
        -- You do not have enough gil.  (Should never see this)
        player:SendGameMessage(player, worldMaster, 25065, MESSAGE_TYPE_SYSTEM);
    end
    return
end


-- What an NPC pays for one of the item at this quality (1 = NQ, 2-4 =
-- +1 to +3), or nil when shops don't buy it: no sell price in the item
-- data (0 or unknown).
function shopSellPrice(itemId, quality)
    local data = itemId and GetItemGamedata(itemId);
    local price = data and data.sellPrice;
    if (price == nil or price <= 0) then
        return nil;
    end
    if quality == 2 then
        price = math.floor(price * 1.10);
    elseif quality == 3 then
        price = math.floor(price * 1.25);
    elseif quality == 4 then
        price = math.floor(price * 1.50);
    end
    return price;
end

-- The item, quality and unit price the bag holds at `slot` (0-based) right
-- now, for the sell window's price box. All nil for an empty slot; the
-- price is nil when shops don't buy the item.
function shopSellQuote(player, slot)
    local held = player:GetItemPackage(INVENTORY_NORMAL):GetItemAtSlot(slot);
    if (held == nil) then
        return nil, nil, nil;
    end
    local quality = held.quality or 1;
    return held.itemId, quality, shopSellPrice(held.itemId, quality);
end

GIL_CAP = 999999999;

-- Sell `quantity` from the bag slot `slot` (0-based) to an NPC. The slot
-- must still hold the quoted item at the quoted quality and at least that
-- many; the price comes from what it holds now. The server checks it all
-- again (and refuses equipped gear), then removes the items and pays for
-- what it removed in one step (#907). Returns true when the sale was sent.
function sellItem(player, slot, quantity, quotedItemId, quotedQuality, currency)
    quantity = math.tointeger(quantity) or 0;
    local bag = player:GetItemPackage(INVENTORY_NORMAL);
    local held = bag:GetItemAtSlot(slot);
    if (held == nil or held.itemId ~= quotedItemId
        or (held.quality or 1) ~= quotedQuality or currency == nil) then
        return false;
    end
    local quality = held.quality or 1;
    local price = shopSellPrice(held.itemId, quality);
    if (price == nil or quantity < 1
        or (held.quantity ~= nil and quantity > held.quantity)) then
        return false;
    end
    local cost = quantity * price;
    local balance = player:GetItemPackage(INVENTORY_CURRENCY):GetItemQuantity(currency) or 0;
    if (balance + cost > GIL_CAP) then
        return false;
    end

    -- The server sends "You sell ..." when the sale goes through.
    bag:SellItemAtSlot(slot, quantity, held.itemId, quality, price, currency);
    -- What the visit expects to have left grows by the sale too. A buy
    -- takes the lower of this and the fresh bag, so a refused sale can't
    -- let a buy spend gil that isn't there.
    local left = leftThisVisit[player];
    if (left ~= nil and left[currency] ~= nil) then
        left[currency] = left[currency] + cost;
    end
    return true;
end
