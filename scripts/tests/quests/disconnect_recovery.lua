-- Saves a disconnect mid-scene could leave before #969: every part of a
-- step done, but the step itself not taken, so nothing was left to do.
-- The scripts now take the step before the scene; these specs cover a save
-- already in that state, which a marked NPC now finishes.

-- The job armor hunts: all four pieces found, the quest still open.
local HUNTS = {
    { code = "Mnk0j5", id = 111225, seq = 0, giver = 1060032 }, -- Widargelt
    { code = "Pld0j4", id = 111284, seq = 0, giver = 1060042 }, -- Jenlyns
    { code = "Blm0j5", id = 111265, seq = 0, giver = 1060038 }, -- Da Za
    { code = "Drg0j4", id = 111324, seq = 10, giver = 1060040 }, -- Alberic
    { code = "Brd0j5", id = 111305, seq = 0, giver = 1060039 }, -- Jehantel
    { code = "War0j4", id = 111204, seq = 0, giver = 1060028 }, -- the curious gorge
}

describe("Disconnect recovery (#969) - job armor hunts", function()
    for _, hunt in ipairs(HUNTS) do
        it(hunt.code .. ": every piece found, the giver finishes the quest", function()
            local w = walkthrough.start(hunt.code, hunt.seq)
            for flag = 0, 3 do
                w:setFlag(flag)
            end
            w:stateChange(hunt.seq):expectEnpc(hunt.giver, QFLAG_REWARD)
            w:talk(hunt.giver):expectCompleted(hunt.id)
        end)
    end

    it("Whm0j5: every piece found, Raya-O-Senna's closing scene finishes it", function()
        local RAYA = 1001570
        local w = walkthrough.start("Whm0j5", 0)
        for flag = 0, 3 do
            w:setFlag(flag)
        end
        w:stateChange(0):expectEnpc(RAYA, QFLAG_REWARD)
        w:talk(RAYA):expectDelegate("processEvent_RAYA_O_clear"):ack()
            :expectCompleted(111245)
    end)

    it("Mnk0j5: with a piece still to find, the giver only talks", function()
        local w = walkthrough.start("Mnk0j5", 0)
        for flag = 0, 2 do
            w:setFlag(flag)
        end
        w:stateChange(0):expectEnpc(1060032, QFLAG_NONE)
        w:talk(1060032):expectDelegate("processEvent_WIDARGELT_Follow"):ack()
        w:expectSequence(0)
    end)
end)

describe("Disconnect recovery (#969) - counted steps", function()
    it("Etc5l3: five bombs counted at SEQ_005, Alret finishes the quest", function()
        local ALRET = 1002114
        local w = walkthrough.start("Etc5l3", 5)
        w:counter(0, 5)
        w:stateChange(5):expectEnpc(ALRET, QFLAG_REWARD)
        w:talk(ALRET):expectDelegate("processEvent_020"):ack()
            :expectDelegate("sqrwa"):ack()
            :expectCompleted(110841)
    end)

    it("Gcl304: every metal tested at SEQ_005, Nolan finishes the quest", function()
        local NOLAN = 1001697
        local w = walkthrough.start("Gcl304", 5)
        w:counter(0, 3)
        w:stateChange(5):expectEnpc(NOLAN, QFLAG_REWARD)
        w:talk(NOLAN):expectDelegate("processEvent_015"):ack()
            :expectDelegate("sqrwa"):ack()
            :expectCompleted(111420)
    end)

    -- The count each test adds comes from IncCounter's return value.
    it("Gcl304: the first metal tested counts one and stays at SEQ_005", function()
        local w = walkthrough.start("Gcl304", 5)
        w:push(1090349):expectDelegate("processEvent_010"):answer(1)
            :expectFlagSet(0):expectDelegate("processEvent_010_01"):ack()
            :expectSequence(5)
    end)

    it("Gcl304: the third metal tested moves on to SEQ_015", function()
        local w = walkthrough.start("Gcl304", 5)
        w:counter(0, 2)
        w:push(1090351):expectDelegate("processEvent_010"):answer(1)
            :expectFlagSet(2):expectStartSequence(15)
    end)

    it("Gcu304: the first pile poisoned counts one and stays at SEQ_010", function()
        local w = walkthrough.start("Gcu304", 10)
        w:push(1090355):expectDelegate("processEvent_010"):answer(1)
            :expectFlagSet(0):expectDelegate("processEvent_010_01"):ack()
            :expectSequence(10)
    end)

    it("Gcu304: the third pile poisoned moves on to SEQ_015", function()
        local w = walkthrough.start("Gcu304", 10)
        w:counter(0, 2)
        w:push(1090357):expectDelegate("processEvent_010"):answer(1)
            :expectFlagSet(2):expectStartSequence(15)
    end)

    it("Gcu304: every pile poisoned at SEQ_010, Jandonaut finishes the quest", function()
        local JANDONAUT = 1001699
        local w = walkthrough.start("Gcu304", 10)
        w:counter(0, 3)
        w:stateChange(10):expectEnpc(JANDONAUT, QFLAG_REWARD)
        w:talk(JANDONAUT):expectDelegate("processEvent_015"):ack()
            :expectDelegate("sqrwa"):ack()
            :expectCompleted(111820)
    end)

    it("Etc304: all thirteen prayers said, the last mark finishes the quest", function()
        local THALIAK = 1080125
        local w = walkthrough.start("Etc304", 40)
        w:counter(0, 13)
        w:stateChange(40):expectEnpc(THALIAK, QFLAG_REWARD)
        w:talk(THALIAK):expectDelegate("sqrwa"):ack()
            :expectCompleted(110869)
    end)
end)

describe("Disconnect recovery (#969) - Grand Company enlistment", function()
    local ENLIST = {
        { code = "Com0l2", id = 111402, npc = 1500199, scene = "processEventGUINCUMEnd" },
        { code = "Com0g2", id = 111602, npc = 1500200, scene = "processEventFulkeEnd" },
        { code = "Com0u2", id = 111802, npc = 1500198, scene = "processEventAUBREYFinal" },
    }
    for _, q in ipairs(ENLIST) do
        it(q.code .. ": enlisted at SEQ_000, the officer's closing scene finishes it", function()
            local w = walkthrough.start(q.code, 0)
            w:stateChange(0):expectEnpc(q.npc, QFLAG_REWARD)
            w:talk(q.npc):expectDelegate(q.scene):ack():expectCompleted(q.id)
        end)
    end
end)
