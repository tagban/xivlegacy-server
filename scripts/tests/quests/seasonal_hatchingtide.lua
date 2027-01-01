-- Hatching-tide: "The Dreamer's Gospel" (Spl0l1; Spl0g1 and Spl0u1 share
-- quests/spl/hatchgospel.lua). The Dreamer's eggs go back with the quest
-- when it ends without the trade; flags 1-12 name the kinds she gave
-- (flag = egg id - 10012000).

local MOTTE      = 1001592 -- the Dreamer in Limsa Lominsa
local EARTH_EGG  = 10012008
local FIRE_EGG   = 10012007
local EARTH_FLAG = 8

describe("The Dreamer's Gospel (Spl0l1)", function()
    it("SEQ_000: another egg from the Dreamer", function()
        local w = walkthrough.start("Spl0l1", 0)
        w:talk(MOTTE):expectDelegate("processEvent000_over10"):ack()
    end)

    it("ended without the trade: the Dreamer's egg goes back", function()
        local w = walkthrough.start("Spl0l1", 0)
        w:setFlag(EARTH_FLAG)
        w:give(EARTH_EGG, 1)
        w:give(FIRE_EGG, 1)
        w:finish(false):expectRemoveItem(EARTH_EGG, 1)
    end)

    it("ended without the trade, her egg no longer held: nothing taken", function()
        local w = walkthrough.start("Spl0l1", 0)
        w:setFlag(EARTH_FLAG)
        w:give(FIRE_EGG, 1)
        w:finish(false):expectNoRemoveItem()
    end)

    it("completed: the eggs stay", function()
        local w = walkthrough.start("Spl0l1", 0)
        w:setFlag(EARTH_FLAG)
        w:give(EARTH_EGG, 1)
        w:finish(true):expectNoRemoveItem()
    end)
end)
