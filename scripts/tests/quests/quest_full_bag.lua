-- Quest steps that give an item with a full bag (#918).
--
-- Each step asks for room before its scene: with a full bag it says so
-- and changes nothing (no scene, step,
-- flag, counter, removal or item), and after one slot is freed the same
-- talk goes on as before. Where the step also takes an item, that slot
-- counts.

local ITEM = 60022   -- "Your inventory is full." (an item mid-quest)
local REWARD = 40228 -- "Unable to receive reward. Make room in your inventory and try again."

-- Full bag: the message, and nothing else moves.
local function refused(w, message)
    w:expectGameMessage(message or ITEM):expectNoProgress():expectNoAddItem():expectNoRemoveItem()
end

describe("Quest gives with a full bag", function()
    it("Tan200 SEQ_010: Lalatta's damaged armor waits for room", function()
        local w = walkthrough.start("Tan200", 10)
        w:fillBag(0)
        w:talk(1000368)
        refused(w)
        w:expectSequence(10)

        w:freeSlot()
        w:talk(1000368):expectDelegate("processEvent020"):ack()
            :expectAddItem(11000044, 1)
            :expectStartSequence(20)
    end)

    it("Tan200 SEQ_020: the repaired armor's slot takes the remnants", function()
        local w = walkthrough.start("Tan200", 20)
        w:give(11000045, 1)
        w:fillBag(0)

        w:talk(1000368)
            :expectRemoveItem(11000045, 1)
            :expectDelegate("processEvent030"):ack()
            :expectAddItem(11000046, 1)
    end)

    it("Tan306 SEQ_020: the pupil's boots wait for room", function()
        local w = walkthrough.start("Tan306", 20)
        w:fillBag(0)
        w:push(1091112)
        refused(w)
        w:expectSequence(20)

        w:freeSlot()
        w:push(1091112):expectDelegate("processEvent023"):ack()
            :expectDelegate("processEvent025"):ack()
            :expectAddItem(11000048, 1)
            :expectStartSequence(27)
    end)

    it("Wvr200 SEQ_010: Deaustie's ripped hood waits for room", function()
        local w = walkthrough.start("Wvr200", 10)
        w:fillBag(0)
        w:talk(1000293)
        refused(w)
        w:expectSequence(10)

        w:freeSlot()
        w:talk(1000293):expectDelegate("processEvent010_2"):ack()
            :expectAddItem(11000055, 1)
            :expectStartSequence(12)
    end)

    it("Alc200 SEQ_000: Nomomo's mole waits for room", function()
        local w = walkthrough.start("Alc200", 0)
        w:fillBag(0)
        w:talk(1001392)
        refused(w)
        w:expectSequence(0)

        w:freeSlot()
        w:talk(1001392):expectDelegate("processEvent010"):ack()
            :expectAddItem(11000076, 1)
            :expectStartSequence(10)
    end)

    it("Alc306 SEQ_000: Damielliot's poultice waits for room", function()
        local w = walkthrough.start("Alc306", 0)
        w:fillBag(0)
        w:talk(1000853)
        refused(w)
        w:expectSequence(0)

        w:freeSlot()
        w:talk(1000853):expectDelegate("processEvent005"):answer(1)
            :expectDelegate("processEvent000"):ack()
            :expectDelegate("processEvent008"):ack()
            :expectDelegate("processEvent009"):ack()
            :expectAddItem(11000078, 1)
            :expectStartSequence(10)
    end)

    it("Gld200 SEQ_010: Z'ssapa's nuggets wait for room", function()
        local w = walkthrough.start("Gld200", 10)
        w:fillBag(0)
        w:talk(1000887)
        refused(w)
        w:expectSequence(10)

        w:freeSlot()
        w:talk(1000887):expectDelegate("processEvent020"):ack()
            :expectAddItem(11000121, 1)
            :expectStartSequence(20)
    end)

    it("Gld306 SEQ_010: Sence's three materials need three slots", function()
        local w = walkthrough.start("Gld306", 10)
        w:fillBag(2)
        w:talk(1001498)
        refused(w)
        w:expectSequence(10)

        w:freeSlot()
        w:talk(1001498):expectDelegate("processEvent012_5"):ack()
            :expectAddItem(11000117, 1)
            :expectAddItem(11000118, 1)
            :expectAddItem(11000119, 1)
            :expectStartSequence(15)
    end)

    it("Cul306 SEQ_050: Gerulf's meat waits for room, and so does his flag", function()
        local w = walkthrough.start("Cul306", 50)
        w:fillBag(0)
        w:talk(1000063)
        refused(w)

        w:freeSlot()
        w:talk(1000063):expectDelegate("processEvent050_4"):ack()
            :expectAddItem(11000074, 1)
            :expectFlagSet(0)
    end)

    it("Wdk300 SEQ_024: Elyn's hat waits for room", function()
        local w = walkthrough.start("Wdk300", 24)
        w:setCounter(0, 2)
        w:fillBag(0)
        w:talk(1000411)
        refused(w, REWARD)
        w:expectSequence(24)

        w:freeSlot()
        w:talk(1000411):expectDelegate("processEventS003_6"):ack()
            :expectAddItem(8010932, 1)
            :expectStartSequence(26)
    end)

    it("Wdk200 SEQ_020: a branch waits for room; swapping one needs none", function()
        local w = walkthrough.start("Wdk200", 20)
        w:fillBag(0)
        w:talk(1091102)
        refused(w)

        -- Holding the sturdy branch: it goes as the supple one comes.
        w = walkthrough.start("Wdk200", 20)
        w:give(11000064, 1)
        w:fillBag(0)
        w:talk(1091102):expectDelegate("processEvent020_4_2"):ack()
            :expectDelegate("processEvent020_4"):answer(1)
            :expectRemoveItem(11000064, 1)
            :expectAddItem(11000063, 1)
    end)

    it("Whm0j5 SEQ_000: a Healer's piece waits for room", function()
        local w = walkthrough.start("Whm0j5", 0)
        w:fillBag(0)
        w:push(1090924)
        refused(w, REWARD)

        w:freeSlot()
        w:push(1090924)
            :expectDelegate("processEvent_getAF_info"):ack()
            :expectFlagSet(0)
            :expectAddItem(8013506, 1)
    end)

    it("Whm0j6 SEQ_000: no fight until the robe has room", function()
        local w = walkthrough.start("Whm0j6", 0)
        w:fillBag(0)
        w:push(1090928)
        refused(w, REWARD)

        w:freeSlot()
        w:push(1090928):expectDelegate("processEventCutSceneBeforeBattle")
    end)

    it("Gcl702 SEQ_005: no salute, rank or seals until the coin has room", function()
        local w = walkthrough.start("Gcl702", 5)
        w:setFlag(0)
        w:fillBag(0)
        w:emote(1500199, "emoteDefault1")
        refused(w, REWARD)
        w:expectSequence(5)

        w:freeSlot()
        w:emote(1500199, "emoteDefault1"):expectDelegate("processEvent010"):ack()
            :expectDelegate("sqrwa"):ack()
            :expectAddItem(10011251, 1)
    end)
    it("Spl0i2: no cookies taken and no prize until the prize has room", function()
        local YVANE, COOKIE, HEAD = 1001791, 3010417, 8013301
        -- Five cookies: paying three leaves the stack, so nothing frees.
        local w = walkthrough.start("Spl0i2", 0)
        w:give(COOKIE, 5)
        w:fillBag(0)
        w:talk(YVANE):expectDelegate("processEventSUMFES001"):answer(11)
            :expectGameMessage(REWARD):expectNoAddItem():expectNoRemoveItem()
        w:expectSequence(0)

        -- Exactly three: the payment empties the stack, so the head fits.
        w = walkthrough.start("Spl0i2", 0)
        w:give(COOKIE, 3)
        w:fillBag(0)
        w:talk(YVANE):expectDelegate("processEventSUMFES001"):answer(11)
            :expectDelegate("processEventSUMFES003"):ack()
            :expectDelegate("processEventSUMFES004"):ack()
            :expectRemoveItem(COOKIE, 3)
            :expectAddItem(HEAD, 1)
            :expectCompleted(110800)
    end)
end)

-- Unique items (#931): the Unsealed Memorandum (10011252) is Unique and
-- both Etc5l3 and Etc5l2 hand it out. Already holding it must not stop
-- Etc5l2 from completing.
describe("Quests that give a Unique item the player already has", function()
    local MEMO, PUSH = 10011252, 1090253

    it("Etc5l2 completes when the memorandum from Etc5l3 is already held", function()
        local w = walkthrough.start("Etc5l2", 5)
        w:unique({MEMO})
        w:give(MEMO, 1)
        w:push(PUSH):expectDelegate("processEvent005_NQ"):ack()
            :expectDelegate("sqrwa"):ack()
            :expectNoAddItem()
            :expectCompleted(110840)
    end)

    it("Etc5l2 gives the memorandum and completes when it isn't held", function()
        local w = walkthrough.start("Etc5l2", 5)
        w:unique({MEMO})
        w:push(PUSH):expectDelegate("processEvent005_NQ"):ack()
            :expectDelegate("sqrwa"):ack()
            :expectAddItem(MEMO, 1)
            :expectCompleted(110840)
    end)
end)

-- A trade whose prize is Unique and already held keeps the payment (#931).
describe("Trades for a Unique prize the player already has", function()
    local WADARD, ZIGGY = 1001585, 1001999
    local CAP_EGGS = {10012001, 10012006, 10012008, 10012010}
    local FANCY = {10012001, 10012002, 10012003, 10012004}
    local PRISTINE_CAP, CHOCOBO_CAP = 8012801, 8012805

    it("Spl0u2: a held egg cap shows as traded and keeps the eggs", function()
        local w = walkthrough.start("Spl0u2", 0)
        w:unique({PRISTINE_CAP, CHOCOBO_CAP})
        w:setFlag(0)
        for _, egg in ipairs(CAP_EGGS) do w:give(egg, 1) end
        w:give(PRISTINE_CAP, 1)
        w:talk(WADARD):expectDelegate("eventBricotExchange"):answer(1)
            :expectNoAddItem():expectNoRemoveItem()
        w:expectSequence(0)
    end)

    it("Spl0u2: the thief won't trade for a Chocobo Egg Cap already held", function()
        local w = walkthrough.start("Spl0u2", 0)
        w:unique({PRISTINE_CAP, CHOCOBO_CAP})
        for _, egg in ipairs(FANCY) do w:give(egg, 1) end
        w:give(CHOCOBO_CAP, 1)
        w:talk(ZIGGY):expectDelegate("eventTwiggyResist"):ack()
            :expectNoAddItem():expectNoRemoveItem()
    end)
end)
