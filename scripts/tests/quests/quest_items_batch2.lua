-- #995 batch 2: the journal's Quest Items column lists what the player
-- holds. Each case starts at a sequence, checks nothing is listed, hands
-- the item(s) over and checks the slot.

local SINGLE = {
    -- quest, sequence, item (slot 1)
    { "Etc1u8", 10, 11000166 },
    { "Etc200", 0, 11000222 },
    { "Etc2g4", 20, 11000202 },
    { "Etc2g5", 10, 11000221 },
    { "Etc2u5", 10, 11000219 },
    { "Etc3l1", 0, 11000175 },
    { "Etc3l2", 7, 11000203 },
    { "Gcg102", 20, 11000422 },
    { "Gcg302", 10, 11000403 },
    { "Gcl304", 5, 11000408 },
    { "Gcu102", 5, 11000421 },
    { "Gcu304", 10, 11000412 },
}

describe("#995 batch 2: one key item in slot 1", function()
    for _, q in ipairs(SINGLE) do
        it(q[1] .. " lists " .. q[3] .. " while held", function()
            local w = walkthrough.start(q[1], q[2])
            w:expectJournalInfo(0, 0, 0, 0, 0)
            w:give(q[3])
            w:expectJournalInfo(1, 0, 0, 0, 0)
        end)
    end
end)

describe("#995 batch 2: two or three key items", function()
    it("Etc2l5: the key in slot 1, the marble in slot 2", function()
        local w = walkthrough.start("Etc2l5", 5)
        w:expectJournalInfo(0, 0, 0, 0, 0)
        w:give(11000227)
        w:expectJournalInfo(1, 0, 0, 0, 0)
        w = walkthrough.start("Etc2l5", 10)
        w:give(11000206)
        w:expectJournalInfo(0, 1, 0, 0, 0)
    end)

    it("Gcg301: the leather scrap in slot 1, the scales in slot 2", function()
        local w = walkthrough.start("Gcg301", 0)
        w:expectJournalInfo(0, 0, 0, 0, 0)
        w:give(11000401)
        w:expectJournalInfo(1, 0, 0, 0, 0)
        w:give(11000402)
        w:expectJournalInfo(1, 1, 0, 0, 0)
    end)

    it("Gcg304: the three balloon parts in slots 1-3", function()
        local w = walkthrough.start("Gcg304", 5)
        w:expectJournalInfo(0, 0, 0, 0, 0)
        w:give(11000409)
        w:expectJournalInfo(1, 0, 0, 0, 0)
        w:give(11000410)
        w:give(11000411)
        w:expectJournalInfo(1, 1, 1, 0, 0)
    end)

    for _, q in ipairs({ "Gcg104", "Gcl104", "Gcu104" }) do
        it(q .. ": the plume in slot 1, the tempest key in slot 2", function()
            local w = walkthrough.start(q, 10)
            w:expectJournalInfo(0, 0, 0, 0, 0)
            w:give(11000431)
            w:expectJournalInfo(1, 0, 0, 0, 0)
            w = walkthrough.start(q, 20)
            w:give(11000432)
            w:expectJournalInfo(0, 1, 0, 0, 0)
        end)
    end

    for _, q in ipairs({ "Gcg101", "Gcl101", "Gcu101" }) do
        it(q .. ": five echo crystals in slots 1-5, the fire crystal in none", function()
            local w = walkthrough.start(q, 10)
            w:expectJournalInfo(0, 0, 0, 0, 0)
            w:give(11000418)
            w:expectJournalInfo(0, 0, 0, 0, 0)
            w:give(11000413)
            w:give(11000414)
            w:expectJournalInfo(1, 1, 0, 0, 0)
            w:give(11000415)
            w:give(11000416)
            w:give(11000417)
            w:expectJournalInfo(1, 1, 1, 1, 1)
        end)
    end

    it("Gld200: the graceful, dashing and adorable sketches in slots 1-3", function()
        local w = walkthrough.start("Gld200", 30)
        w:expectJournalInfo(0, 0, 0, 0, 0)
        w:give(11000110)
        w:expectJournalInfo(0, 0, 1, 0, 0)
        w:give(11000111)
        w:give(11000112)
        w:expectJournalInfo(1, 1, 1, 0, 0)
    end)
end)

describe("#995 batch 2: counted", function()
    it("Fsh200 sends the pixie remora in the bag", function()
        local w = walkthrough.start("Fsh200", 10)
        w:expectJournalInfo(0, 0, 0, 0, 0)
        w:give(11000127)
        w:expectJournalInfo(1, 0, 0, 0, 0)
        w:give(11000127, 2)
        w:expectJournalInfo(3, 0, 0, 0, 0)
    end)

    it("Etc5l3 sends the bomb banes gathered, no longer the item id", function()
        local w = walkthrough.start("Etc5l3", 5)
        w:expectJournalInfo(0, 0, 0, 0, 0)
        w:setCounter(0, 3)
        w:expectJournalInfo(3, 0, 0, 0, 0)
        w:setCounter(0, 5)
        w:expectJournalInfo(5, 0, 0, 0, 0)
    end)
end)
