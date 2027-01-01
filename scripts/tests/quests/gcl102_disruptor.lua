-- Gcl102 (#1013): the Maelstrom's Imperial Disruptor is 11000423, the one
-- the client's journal lists for this quest (11000421 is the Flames' in
-- Gcu102). Saves from before the fix hold 11000421; the report takes either
-- back, and Quest Items lists either while it is held (#995).
local RASHAHT       = 1001810
local DISRUPTOR     = 11000423
local OLD_DISRUPTOR = 11000421

describe("#1013 Gcl102: the Maelstrom's disruptor", function()
    it("a new run: R'ashaht gives 11000423 and Quest Items lists it", function()
        local w = walkthrough.start("Gcl102", 0)
        w:expectJournalInfo(0, 0, 0, 0, 0)
        w:talk(RASHAHT):expectDelegate("processEventRashaht"):ack()
            :expectAddItem(DISRUPTOR)
            :expectSequence(10)
        w:expectJournalInfo(1, 0, 0, 0, 0)
    end)

    it("the report takes 11000423 back", function()
        local w = walkthrough.start("Gcl102", 30)
        w:give(DISRUPTOR)
        w:expectJournalInfo(1, 0, 0, 0, 0)
        w:talk(RASHAHT):expectDelegate("processEventClear"):ack()
            :expectDelegate("sqrwa"):ack()
            :expectRemoveItem(DISRUPTOR)
            :expectCompleted(111427)
    end)

    for _, seq in ipairs({ 10, 30 }) do
        it("a save at " .. seq .. " holding the old 11000421: listed, and taken back", function()
            local w = walkthrough.start("Gcl102", seq)
            w:give(OLD_DISRUPTOR)
            w:expectJournalInfo(1, 0, 0, 0, 0)
            if seq == 30 then
                w:talk(RASHAHT):expectDelegate("processEventClear"):ack()
                    :expectDelegate("sqrwa"):ack()
                    :expectRemoveItem(OLD_DISRUPTOR)
                    :expectCompleted(111427)
            end
        end)
    end

    it("without a disruptor, slot 1 is 0", function()
        local w = walkthrough.start("Gcl102", 20)
        w:expectJournalInfo(0, 0, 0, 0, 0)
    end)
end)
