-- Quest rewards with a full bag (#933).
--
-- Every quest script with a reward room check is driven here, without a
-- hand-written walk: the runner finds the talk or push that answers 40228
-- ("Unable to receive reward. Make room in your inventory and try again.")
-- with a full bag, checks it queued nothing but that line and EndEvent (no
-- scene, EXP, gil, item, step or completion), then runs the same action
-- with room and expects the reward as before.

-- Every quest with a reward room check (#933 and the #918 ones). A file
-- that loses its check, or gains one, fails the first case below.
local GUARDED = {}
for _, f in ipairs({
    "blm/blm0j5.lua",
    "blm/blm0j6.lua",
    "brd/brd0j5.lua",
    "brd/brd0j6.lua",
    "drg/drg0j4.lua",
    "drg/drg0j6.lua",
    "etc/etc101.lua",
    "etc/etc1g0.lua",
    "etc/etc1g1.lua",
    "etc/etc1g2.lua",
    "etc/etc1g4.lua",
    "etc/etc1g5.lua",
    "etc/etc1g6.lua",
    "etc/etc1g8.lua",
    "etc/etc1l0.lua",
    "etc/etc1l1.lua",
    "etc/etc1l3.lua",
    "etc/etc1l5.lua",
    "etc/etc1l6.lua",
    "etc/etc1l7.lua",
    "etc/etc1l8.lua",
    "etc/etc1l9.lua",
    "etc/etc1u0.lua",
    "etc/etc1u1.lua",
    "etc/etc1u2.lua",
    "etc/etc1u4.lua",
    "etc/etc1u5.lua",
    "etc/etc1u6.lua",
    "etc/etc1u7.lua",
    "etc/etc1u8.lua",
    "etc/etc1u9.lua",
    "etc/etc2g0.lua",
    "etc/etc2g2.lua",
    "etc/etc2g3.lua",
    "etc/etc2g5.lua",
    "etc/etc2i0.lua",
    "etc/etc2l0.lua",
    "etc/etc2l1.lua",
    "etc/etc2l5.lua",
    "etc/etc2u0.lua",
    "etc/etc2u1.lua",
    "etc/etc2u2.lua",
    "etc/etc2u5.lua",
    "etc/etc303.lua",
    "etc/etc3g0.lua",
    "etc/etc3g1.lua",
    "etc/etc3g3.lua",
    "etc/etc3l0.lua",
    "etc/etc3l1.lua",
    "etc/etc3l3.lua",
    "etc/etc3u0.lua",
    "etc/etc3u1.lua",
    "etc/etc3u3.lua",
    "etc/etc3u9.lua",
    "etc/etc5l2.lua",
    "gcg/gcg702.lua",
    "gcl/gcl702.lua",
    "gcu/gcu702.lua",
    "gla/gla200.lua",
    "mnk/mnk0j5.lua",
    "mnk/mnk0j6.lua",
    "pld/pld0j4.lua",
    "pld/pld0j6.lua",
    "spl/spl0g1.lua",
    "spl/spl0g2.lua",
    "spl/spl0i2.lua",
    "spl/spl0i3.lua",
    "spl/spl0i4.lua",
    "spl/spl0l1.lua",
    "spl/spl0l2.lua",
    "spl/spl0u1.lua",
    "spl/spl0u2.lua",
    "spl/spl101.lua",
    "war/war0j4.lua",
    "war/war0j6.lua",
    "wdk/wdk300.lua",
    "whm/whm0j5.lua",
    "whm/whm0j6.lua",
    "wld/wld0g1.lua",
    "wld/wld0g2.lua",
    "wld/wld0g3.lua",
    "wld/wld0g4.lua",
    "wld/wld0l1.lua",
    "wld/wld0l2.lua",
    "wld/wld0l3.lua",
    "wld/wld0l4.lua",
    "wld/wld0u1.lua",
    "wld/wld0u2.lua",
    "wld/wld0u3.lua",
}) do GUARDED[f] = true end

-- Actions that give one piece of several, or open a quest battle whose
-- win gives the reward, instead of completing the quest at once.
local EXPECT = {
    ["mnk/mnk0j5.lua"] = "give",
    ["pld/pld0j4.lua"] = "give",
    ["blm/blm0j5.lua"] = "give",
    ["drg/drg0j4.lua"] = "give",
    ["brd/brd0j5.lua"] = "give",
    ["war/war0j4.lua"] = "give",
    ["whm/whm0j5.lua"] = "give",
    ["wdk/wdk300.lua"] = "give",     -- the hat mid-quest (#919)
    ["blm/blm0j6.lua"] = "battle",
    ["brd/brd0j6.lua"] = "battle",
    ["whm/whm0j6.lua"] = "battle",
}

-- Trades behind a menu: the runner can't pick the right choice, so they
-- have their own specs (below, and Spl0i2 in quest_full_bag.lua).
local OWN_SPEC = {
    ["spl/spl0i2.lua"] = "the All Saints prize menu (quest_full_bag.lua)",
    ["spl/spl0g2.lua"] = "the hatching cap and thief trades (below)",
    ["spl/spl0l2.lua"] = "the hatching cap and thief trades (below)",
    ["spl/spl0u2.lua"] = "the hatching cap and thief trades (below)",
    ["spl/spl101.lua"] = "the same hatching trades (below)",
}

describe("Quest rewards with a full bag", function()
    it("every reward check is in the list, and only those", function()
        local found = {}
        for _, file in ipairs(walkthrough.rewardGuardFiles()) do
            found[file] = true
            if (not GUARDED[file]) then
                error(file .. " has a reward room check but isn't in GUARDED")
            end
        end
        for file in pairs(GUARDED) do
            if (not found[file]) then
                error(file .. " lost its reward room check")
            end
        end
    end)

    local files = {}
    for file in pairs(GUARDED) do table.insert(files, file) end
    table.sort(files)
    for _, file in ipairs(files) do
        if (OWN_SPEC[file] == nil) then
            it(file, function()
                walkthrough.rewardSweep(file, EXPECT[file])
            end)
        end
    end
end)

describe("Hatching-tide trades with a full bag", function()
    local WADARD, ZIGGY = 1001585, 1001999        -- Ul'dah's helper and thief
    local CAP_EGGS = {10012001, 10012006, 10012008, 10012010} -- archon, lightning, earth, water
    local FANCY = {10012001, 10012002, 10012003, 10012004}
    local PRISTINE_CAP, CHOCOBO_CAP = 8012801, 8012805

    it("Spl0u2: the cap waits when the eggs leave no slot free", function()
        -- Two of each egg: the trade leaves every stack, so no slot frees.
        local w = walkthrough.start("Spl0u2", 0)
        w:setFlag(0)
        for _, egg in ipairs(CAP_EGGS) do w:give(egg, 2) end
        w:fillBag(0)
        w:talk(WADARD):expectDelegate("eventBricotExchange"):answer(1)
            :expectGameMessage(40228):expectNoAddItem():expectNoRemoveItem()
        w:expectSequence(0)

        -- One of each: the eggs' slots take the cap.
        w = walkthrough.start("Spl0u2", 0)
        w:setFlag(0)
        for _, egg in ipairs(CAP_EGGS) do w:give(egg, 1) end
        w:fillBag(0)
        w:talk(WADARD):expectDelegate("eventBricotExchange"):answer(1)
            :expectRemoveItem(CAP_EGGS[1], 1)
            :expectAddItem(PRISTINE_CAP, 1)
            :expectCompleted(110790)
    end)

    it("Spl0u2: the thief's cap waits when the eggs leave no slot free", function()
        local w = walkthrough.start("Spl0u2", 0)
        for _, egg in ipairs(FANCY) do w:give(egg, 2) end
        w:fillBag(0)
        w:talk(ZIGGY):expectGameMessage(40228):expectNoAddItem():expectNoRemoveItem()

        w = walkthrough.start("Spl0u2", 0)
        for _, egg in ipairs(FANCY) do w:give(egg, 1) end
        w:fillBag(0)
        w:talk(ZIGGY):expectDelegate("eventTwiggyExchange"):ack()
            :expectRemoveItem(FANCY[1], 1)
            :expectAddItem(CHOCOBO_CAP, 1)
    end)
end)
