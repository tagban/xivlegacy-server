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

-- "Eggs of a Feather" (Spl101): the thief's motley egg sells, so only one
-- is out at a time (flag 9, cleared when a set uses it), and it goes back
-- when the quest ends without completing.
local TWIGGY      = 1001998 -- the thief in Gridania
local MOTLEY_EGG  = 10012022
local MOTLEY_FLAG = 9

describe("Spl101: the thief's motley egg", function()
    it("first ask: the egg, and the flag that it is out", function()
        local w = walkthrough.start("Spl101", 0)
        w:talk(TWIGGY):expectDelegate("processEvent000_5"):ack()
            :expectAddItem(MOTLEY_EGG, 1):expectFlagSet(MOTLEY_FLAG)
    end)

    it("sold and asked again: no second egg", function()
        local w = walkthrough.start("Spl101", 0)
        w:setFlag(MOTLEY_FLAG)
        w:talk(TWIGGY):expectDelegate("processEvent000_5"):ack():expectNoAddItem()
    end)

    it("dropped: the egg goes back", function()
        local w = walkthrough.start("Spl101", 0)
        w:setFlag(MOTLEY_FLAG)
        w:give(MOTLEY_EGG, 1)
        w:finish(false):expectRemoveItem(MOTLEY_EGG, 1)
    end)

    it("completed: the egg stays", function()
        local w = walkthrough.start("Spl101", 0)
        w:setFlag(MOTLEY_FLAG)
        w:give(MOTLEY_EGG, 1)
        w:finish(true):expectNoRemoveItem()
    end)
end)
