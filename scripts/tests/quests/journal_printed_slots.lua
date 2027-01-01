-- #1016: the numbers the journal's Current text prints come from the
-- script's own constants, not 0 ("0 minutes", "level 0").

local RAID = {
    -- quest, sequence to look at, time limit, party size, entry level
    { "Com5g0", 10, 60, 4, 25 },
    { "Com5g1", 15, 60, 4, 45 },
    { "Com5l0", 10, 60, 4, 25 },
    { "Com5l1", 15, 60, 4, 45 },
    { "Com5u0", 5, 60, 4, 25 },
    { "Com5u1", 15, 60, 4, 45 },
}

describe("#1016 raid quests print their limits", function()
    for _, r in ipairs(RAID) do
        it(r[1] .. ": slots 2-4 are the time limit, party size and level", function()
            -- nothing held: the item slots (1 and 5) are 0
            walkthrough.start(r[1], r[2]):expectJournalInfo(0, r[3], r[4], r[5], 0)
        end)
    end
end)

describe("#1016 count texts", function()
    it("Etc1g1 prints three hearths", function()
        walkthrough.start("Etc1g1", 0):expectJournalInfo(0, 0, 0, 0, 3)
    end)

    it("Etc1l3 prints eight to bring back", function()
        walkthrough.start("Etc1l3", 0):expectJournalInfo(0, 0, 0, 0, 8)
    end)
end)
