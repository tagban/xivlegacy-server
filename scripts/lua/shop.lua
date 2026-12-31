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
            -- Your inventory is full.
            player:SendGameMessage(player, worldMaster, 60022, MESSAGE_TYPE_SYSTEM);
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


function sellItem(player, itemId, quantity, quality, itemPrice, slot, currency)
    local worldMaster = GetWorldMaster();
    local bag = player:GetItemPackage(INVENTORY_NORMAL);
    quantity = math.tointeger(quantity) or 1;

    -- Only pay for what the slot really holds: the item the client asked
    -- about, at least this many, at a known price in a known currency
    -- (#907). Anything else sells nothing.
    local held = bag:GetItemAtSlot(slot);
    if (held == nil or held.itemId ~= itemId or quantity < 1
        or (held.quantity ~= nil and quantity > held.quantity) or itemPrice == nil
        or currency == nil) then
        return;
    end
    local cost = quantity * itemPrice;

    -- Take the item first and pay after, so a sale that fails part way
    -- can't leave the player both the item and the gil.
    bag:RemoveItemAtSlot(slot, quantity);
    player:GetItemPackage(INVENTORY_CURRENCY):AddItem(currency, cost);
    -- What the visit expects to have left grows by the sale too.
    local left = leftThisVisit[player];
    if (left ~= nil and left[currency] ~= nil) then
        left[currency] = left[currency] + cost;
    end
    -- You sell <quantity> <itemId> <quality> for <cost> gil.
    player:SendGameMessage(player, worldMaster, 25075, MESSAGE_TYPE_SYSTEM, itemId, quality, quantity, cost);
end