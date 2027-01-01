-- Hand-ins whose item can't be made again at the hand-in step without
-- help: its story material was given once by an earlier step, or its
-- recipe is open at an earlier step only. A disconnect during the hand-in's
-- scene used to take the item and keep the step (#969). At the hand-in NPC,
-- a player holding neither the item nor its materials gets the materials
-- again; a player who still holds them gets nothing.

local MOLE, MEDICINE = 11000076, 11000077
local POULTICE, SALVE = 11000078, 11000079
local NUGGETS, BROOCH = 11000121, 11000108
local ORE, SHARDS, SILVERWATER, REPLICA = 11000117, 11000118, 11000119, 11000116
local DAMAGED_ARMOR, REPAIRED_ARMOR = 11000044, 11000045
local RIPPED_HOOD, RED_HOOD = 11000055, 11000054
local GLOVES = 11000056

local SLYHHIA, DAMIELLIOT = 1000932, 1000853
local COLBERNOUX, ELECOTTE = 1000949, 1000950
local LALATTA, DEAUSTIE = 1000368, 1000293

describe("Hand-in recovery (#969)", function()
    it("Alc200 SEQ_015: no medicine and no mole, Slyhhia gives the mole again", function()
        local w = walkthrough.start("Alc200", 15)
        w:talk(SLYHHIA):expectDelegate("processEvent015_6"):answer(1)
            :expectAddItem(MOLE, 1):expectSequence(15)
    end)

    it("Alc200 SEQ_015: holding the mole, nothing more", function()
        local w = walkthrough.start("Alc200", 15)
        w:give(MOLE, 1)
        w:talk(SLYHHIA):expectDelegate("processEvent015_6"):answer(1):expectNoAddItem()
    end)

    it("Alc306 SEQ_010: no salve and no poultice, the poultice again", function()
        local w = walkthrough.start("Alc306", 10)
        w:talk(DAMIELLIOT):expectDelegate("processEvent009_2"):ack()
            :expectAddItem(POULTICE, 1)
    end)

    it("Alc306 SEQ_010: holding the salve, it is handed in instead", function()
        local w = walkthrough.start("Alc306", 10)
        w:give(SALVE, 1)
        w:talk(DAMIELLIOT):expectDelegate("processEvent010"):ack()
            :expectRemoveItem(SALVE, 1):expectNoAddItem()
    end)

    it("Gld200 SEQ_032: no brooch and no nuggets, the nuggets again", function()
        local w = walkthrough.start("Gld200", 32)
        w:talk(COLBERNOUX):expectDelegate("processEvent030_2"):ack()
            :expectAddItem(NUGGETS, 1)
    end)

    it("Gld306 SEQ_015: no replica, the materials not held are given again", function()
        local w = walkthrough.start("Gld306", 15)
        w:give(ORE, 1)
        w:talk(ELECOTTE):expectDelegate("processEvent010_2"):ack()
            :expectAddItem(SHARDS, 1):expectAddItem(SILVERWATER, 1)
    end)

    it("Tan200 SEQ_020: no repaired armor and no damaged armor, the damaged armor again", function()
        local w = walkthrough.start("Tan200", 20)
        w:talk(LALATTA):expectDelegate("processEvent020_10"):ack()
            :expectAddItem(DAMAGED_ARMOR, 1)
    end)

    it("Tan200 SEQ_020: holding the damaged armor, nothing more", function()
        local w = walkthrough.start("Tan200", 20)
        w:give(DAMAGED_ARMOR, 1)
        w:talk(LALATTA):expectDelegate("processEvent020_10"):ack():expectNoAddItem()
    end)

    it("Wvr200 SEQ_012: no hood and no ripped hood, Deaustie gives the ripped hood again", function()
        local w = walkthrough.start("Wvr200", 12)
        w:talk(DEAUSTIE):expectDelegate("processEvent012_2"):ack()
            :expectAddItem(RIPPED_HOOD, 1)
    end)

    it("Wvr306 SEQ_010: fewer than ten pairs, back to the mines (SEQ_009)", function()
        local w = walkthrough.start("Wvr306", 10)
        w:give(GLOVES, 3)
        w:talk(DEAUSTIE):expectDelegate("processEvent005_2"):ack()
            :expectStartSequence(9)
    end)
end)
