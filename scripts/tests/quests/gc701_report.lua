-- Gc?701 (shared gc701.lua), #1009: after the duty the commander sees you
-- off first (the client's step 2), then the officer hears the report (step
-- 3) and the salute promotes (step 4). Each nation's quest id separately.
local NATIONS = {
    { code = "Gcl701", officer = 1500199, commander = 1001833,
      done = "processEventAlain2", report = "processEventGuincum", sent = "processEventStartAfter" },
    { code = "Gcg701", officer = 1500200, commander = 1001835,
      done = "processEventVORSAILEcomp", report = "processEventFULKEevent", sent = "processEventFULKEhint2" },
    { code = "Gcu701", officer = 1500198, commander = 1001834,
      done = "processEvent015", report = "processEvent020", sent = "processEvent000_2" },
}
local FLAG_THANKED  = 1
local FLAG_REPORTED = 2

for _, n in ipairs(NATIONS) do
    describe("#1009 " .. n.code .. ": the commander, then the officer", function()
        it("SEQ_005: the commander's icon; the officer sends you back to him", function()
            local w = walkthrough.start(n.code, 5)
            w:stateChange(5):expectEnpc(n.commander, QFLAG_TALK):expectEnpc(n.officer, QFLAG_NONE)
            w:talk(n.officer):expectDelegate(n.sent):ack()
            w:talk(n.commander):expectDelegate(n.done):ack():expectFlagSet(FLAG_THANKED)
            w:stateChange(5):expectEnpc(n.officer, QFLAG_REWARD):expectEnpc(n.commander, QFLAG_NONE)
            w:talk(n.officer):expectDelegate(n.report):ack():expectFlagSet(FLAG_REPORTED)
        end)

        -- A save from before #1009 that reported first keeps its report.
        it("SEQ_005, a save that already reported: the officer's icon stays", function()
            local w = walkthrough.start(n.code, 5)
            w:setFlag(FLAG_REPORTED)
            w:stateChange(5):expectEnpc(n.officer, QFLAG_REWARD)
        end)
    end)
end

-- Quest Items (#995): the War Merit counter in slot 1, in every company.
for _, n in ipairs(NATIONS) do
    describe(n.code .. " Quest Items", function()
        it("slot 1 is the War Merit earned", function()
            local w = walkthrough.start(n.code, 0)
            w:expectJournalInfo(0, 0, 0, 0, 0)
            w:setCounter(0, 350)
            w:expectJournalInfo(350, 0, 0, 0, 0)
        end)
    end)
end
