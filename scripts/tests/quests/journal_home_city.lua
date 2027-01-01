-- #1019: Man200 and Man406 send the home city in slot 3, which picks the
-- journal text's variant (the contact at Man200 step 10, the Scion who
-- saves you at Man406 steps 20 and 25). No home city shows Ul'dah's.

describe("#1019 Man200 slot 3 is the home city", function()
    for town = 1, 3 do
        it("town " .. town .. " sends " .. town, function()
            local w = walkthrough.start("Man200", 10)
            w:setInitialTown(town)
            w:expectJournalInfo(0, 0, town, 0, 0)
        end)
    end

    it("after the companion is named, slot 1 turns 1 and slot 3 stays", function()
        local w = walkthrough.start("Man200", 27)
        w:setInitialTown(2)
        w:setFlag(3)
        w:expectJournalInfo(1, 0, 2, 0, 0)
    end)

    it("a save with no home city sends Ul'dah's (3)", function()
        local w = walkthrough.start("Man200", 10)
        w:setInitialTown(0)
        w:expectJournalInfo(0, 0, 3, 0, 0)
    end)
end)

describe("#1019 Man406 slot 3 is the home city", function()
    for town = 1, 3 do
        it("town " .. town .. " sends " .. town .. " at steps 20 and 25", function()
            local w = walkthrough.start("Man406", 45)
            w:setInitialTown(town)
            w:expectJournalInfo(0, 0, town, 0, 0)
            w = walkthrough.start("Man406", 50)
            w:setInitialTown(town)
            w:expectJournalInfo(0, 0, town, 0, 0)
        end)
    end

    it("a save with no home city sends Ul'dah's (3)", function()
        local w = walkthrough.start("Man406", 45)
        w:setInitialTown(0)
        w:expectJournalInfo(0, 0, 3, 0, 0)
    end)
end)
