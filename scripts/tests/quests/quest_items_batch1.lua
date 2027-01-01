-- #995 Quest Items, batch 1: what getJournalInformation sends follows what
-- the player holds. The journal gate checks every quest at every state the
-- explorer reaches; these cases pin the hand-overs and the getters that
-- aren't a plain "held".

local FULKE     = 1500200 -- Com0g4
local RADULF    = 1001334
local LETTER    = 11000257
local DESIGNS   = 11000258
local GUINCUM   = 1500199 -- Com0l4
local EBRELNAUX = 1060011
local RADIO     = 11000259

describe("#995 Com0g4: the letter", function()
    it("Fulke's report at 010 gives the letter, listed at 015", function()
        local w = walkthrough.start("Com0g4", 10)
        w:expectJournalInfo(0, 0, 0, 0, 0)
        w:talk(FULKE):expectDelegate("processEventFulke"):ack()
            :expectAddItem(LETTER)
            :expectSequence(15)
        w:expectJournalInfo(1, 0, 0, 0, 0)
    end)

    it("Radulf takes the letter and gives the designs", function()
        local w = walkthrough.start("Com0g4", 15)
        w:give(LETTER)
        w:talk(RADULF):expectDelegate("processEventRadulf"):ack()
            :expectRemoveItem(LETTER)
            :expectAddItem(DESIGNS)
            :expectSequence(20)
        w:expectJournalInfo(0, 1, 0, 0, 0)
    end)

    it("a save at 015 from before the letter was given still lists it", function()
        local w = walkthrough.start("Com0g4", 15)
        w:expectJournalInfo(1, 0, 0, 0, 0)
    end)
end)

describe("#995 Com0l4: the transceiver", function()
    it("Guincum's report at 010 gives it, listed at 015", function()
        local w = walkthrough.start("Com0l4", 10)
        w:expectJournalInfo(0, 0, 0, 0, 0)
        w:talk(GUINCUM):expectDelegate("processEvent_010"):ack()
            :expectAddItem(RADIO)
            :expectSequence(15)
        w:expectJournalInfo(1, 0, 0, 0, 0)
    end)

    it("Ebrelnaux takes it", function()
        local w = walkthrough.start("Com0l4", 15)
        w:give(RADIO)
        w:talk(EBRELNAUX):expectDelegate("processEvent_015"):ack()
            :expectRemoveItem(RADIO)
            :expectSequence(20)
        w:expectJournalInfo(0, 0, 0, 0, 0)
    end)
end)

describe("#995 Com5l0: slot 5 names the one item held", function()
    -- slots 2-4: the time limit, party size and level the text prints (#1016)
    it("petition 1, urn 2, accumulator 3, none 0", function()
        local w = walkthrough.start("Com5l0", 0)
        w:expectJournalInfo(0, 60, 4, 25, 0)
        w:give(11000267)
        w:expectJournalInfo(0, 60, 4, 25, 1)
        w = walkthrough.start("Com5l0", 5)
        w:give(11000268)
        w:expectJournalInfo(0, 60, 4, 25, 2)
        w = walkthrough.start("Com5l0", 15)
        w:give(11000263)
        w:expectJournalInfo(0, 60, 4, 25, 3)
    end)
end)

describe("#995 counted items", function()
    it("Gcl301 sends the slugs slain, 0 before the first", function()
        local w = walkthrough.start("Gcl301", 0)
        w:expectJournalInfo(0, 0, 0, 0, 0)
        w:setCounter(0, 3)
        w:expectJournalInfo(3, 0, 0, 0, 0)
    end)

    it("Sum6a0 lists the lamp only while it is held", function()
        local w = walkthrough.start("Sum6a0", 0)
        w:expectJournalInfo(0, 0, 0, 0, 0)
        w:give(11000351)
        w:expectJournalInfo(1, 0, 0, 0, 0)
    end)

    it("Bsm200 sends 1 while the case is in the bag", function()
        local w = walkthrough.start("Bsm200", 10)
        w:expectJournalInfo(0, 0, 0, 0, 0)
        w:give(11000004)
        w:expectJournalInfo(1, 0, 0, 0, 0)
    end)

    it("Etc1u2 lists the cadaver's item once it is down", function()
        local w = walkthrough.start("Etc1u2", 0)
        w:expectJournalInfo(0, 0, 0, 0, 0)
        w = walkthrough.start("Etc1u2", 1)
        w:expectJournalInfo(1, 0, 0, 0, 0)
    end)
end)
