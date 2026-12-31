-- NPC linkpearl calls (quest:NewNpcLsMsg): the player reads a call by opening
-- the glowing pearl, one line per click, whenever they like. A call opened
-- late, at a step past the one it came at, used to fail in seven story quests
-- and leave the player stuck in the event.

local STORY = {
    -- quest, caller, every step from the first call on
    {"Man0g1", 1, {5, 10, 12, 15, 40, 50, 55, 60, 65, 70, 71, 72, 75, 80, 85, 90, 95, 100, 105}},
    {"Man0l1", 1, {3, 5, 6, 7, 35, 40, 48, 50, 55, 60, 65, 70, 75, 80, 85, 90, 92}},
    {"Man0u1", 1, {15, 45, 50, 57, 58, 60, 65, 70, 75, 80, 85, 90, 95, 100, 105}},
    {"Man1g0", 1, {20, 25, 30, 35, 40, 45, 50, 55, 60, 65}},
    {"Man1l0", 1, {50, 60, 70, 80, 90, 100, 110, 120, 122}},
    {"Man1u0", 1, {20, 25, 30, 35, 40, 45, 50, 55, 60, 65, 70}},
    {"Man206", 6, {5, 10, 15, 20, 25, 30}},
    {"Man2g0", 1, {10, 15, 20, 25, 30, 35, 40, 45, 50, 55, 60}},
    {"Man2l0", 1, {40, 42, 45, 50, 55, 60, 65, 70}},
    {"Man2u0", 1, {25, 30, 35, 40, 45}},
}

describe("NPC linkpearl calls", function()
    for _, quest in ipairs(STORY) do
        local code, from, steps = quest[1], quest[2], quest[3]
        it(code .. ": a call opened at any later step closes its event", function()
            for _, seq in ipairs(steps) do
                -- line 9 is past the end of every call
                for line = 1, 9 do
                    walkthrough.start(code, seq):readCall(from, line):expectCallClosed()
                end
            end
        end)
    end

    it("Man0g1: the intro call still reads after one guild errand", function()
        -- CNTR_SEQ15_LTW 0, CNTR_SEQ15_CNJ 1
        for _, c in ipairs({{1, 0}, {0, 3}, {1, 2}}) do
            walkthrough.start("Man0g1", 15):counter(0, c[1]):counter(1, c[2])
                :readCall(1, 2):expectCallLine(333):expectSequence(15)
        end
        walkthrough.start("Man0g1", 15):counter(0, 1):counter(1, 3)
            :readCall(1, 1):expectCallLine(131):expectSequence(40)
    end)

    it("Man0l1: only the call after both errands moves the quest on", function()
        -- CNTR_SEQ7_CUL 1, CNTR_SEQ7_MSK 2
        walkthrough.start("Man0l1", 7):readCall(1, 1):expectCallLine(339):expectSequence(7)
        walkthrough.start("Man0l1", 7):counter(1, 1):counter(2, 4)
            :readCall(1, 1):expectCallLine(80):expectSequence(35)
    end)

    it("Man0u1: an old call reads on to its end, then stops", function()
        walkthrough.start("Man0u1", 60):readCall(1, 2):expectCallLine(302)
        walkthrough.start("Man0u1", 60):readCall(1, 3):expectCallLine(303)
        walkthrough.start("Man0u1", 60):readCall(1, 4):expectNoCallLine()
    end)

    it("Man0u1: Momodi rings again for a player who missed the call", function()
        local MOMODI = 1000841
        walkthrough.start("Man0u1", 15):counter(0, 1):counter(1, 5)
            :talk(MOMODI):expectDelegate("processEvent017_2"):ack():expectNpcLsMsg(1)
        walkthrough.start("Man0u1", 15):counter(0, 1):counter(1, 5)
            :readCall(1, 1):expectCallLine(301):expectSequence(45)
        -- one errand left: no call yet
        walkthrough.start("Man0u1", 15):counter(0, 0):counter(1, 5)
            :talk(MOMODI):expectDelegate("processEvent017_4"):ack():expectNoNpcLsMsg()
    end)
end)
