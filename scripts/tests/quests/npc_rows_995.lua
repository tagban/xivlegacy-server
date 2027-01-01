-- #995 NPC rows: quests whose step talk, reward or offer sat on the wrong
-- NPC. Each block pins the NPC the client's journal and scenes name, and
-- that a character saved at the old step can still go on.

describe("#995 Sum6w0: the reward is Dauremant's", function()
    local HODDER    = 1002090
    local DAUREMANT = 1002091

    it("SEQ_010: Dauremant holds the reward, Hodder has no step", function()
        local w = walkthrough.start("Sum6w0", 10)
        w:stateChange(10):expectEnpc(DAUREMANT, QFLAG_REWARD):expectEnpc(HODDER, QFLAG_NONE)
        w:talk(HODDER):expectNoProgress()
        w:talk(DAUREMANT):expectDelegate("processEventClear"):ack()
            :expectDelegate("sqrwa"):ack()
            :expectCompleted(110870)
    end)
end)

describe("#995 Man200: named at Tataru, the last scene at Momodi", function()
    local TATARU = 1001046
    local MOMODI = 1000841
    local FLAG_DUTY_COMPLETE   = 2
    local FLAG_COMPANION_NAMED = 3

    -- A save from before #995 (duty done, no name yet) is the same state.
    it("SEQ_027: Tataru names the companion and sends you to the Quicksand", function()
        local w = walkthrough.start("Man200", 27)
        w:setFlag(FLAG_DUTY_COMPLETE)
        w:stateChange(27):expectEnpc(TATARU, QFLAG_TALK)
        w:talk(TATARU):expectDelegate("pEN"):ack()
            :expectDelegate("pE055"):ack()
            :expectDelegate("pE050_2"):ack()
            :expectFlagSet(FLAG_COMPANION_NAMED)
        w:stateChange(27):expectEnpc(MOMODI, QFLAG_REWARD):expectEnpc(TATARU, QFLAG_NONE)
        -- Tataru only repeats her pointer now.
        w:talk(TATARU):expectDelegate("pE050_2"):ack()
        w:talk(MOMODI):expectDelegate("pE060"):ack()
            :expectDelegate("sqrwa"):ack()
            :expectGil(45000)
            :expectCompleted(110013)
    end)
end)

describe("#995 Com0g5: Papalymo, not Thancred", function()
    local PAPALYMO = 1000010
    local THANCRED = 1000185
    local URIANGER = 1500204

    -- The talks check the zone (Gridania, then the South Shroud), which the
    -- walkthrough player doesn't carry; pin who each step arms.
    it("SEQ_010/020/030 arm Papalymo; Thancred has no part", function()
        local w = walkthrough.start("Com0g5", 10)
        w:stateChange(10):expectEnpc(PAPALYMO, QFLAG_TALK):expectNoEnpc(THANCRED)
        w:stateChange(20):expectEnpc(PAPALYMO, QFLAG_TALK):expectNoEnpc(THANCRED)
        w:stateChange(30):expectEnpc(URIANGER, QFLAG_REWARD):expectEnpc(PAPALYMO, QFLAG_NONE)
            :expectNoEnpc(THANCRED)
    end)
end)

describe("#995 Com0l5: Y'shtola after the ceremony", function()
    local YSHTOLA  = 1000001
    local THANCRED = 1000185

    it("SEQ_015: Y'shtola holds the reward", function()
        local w = walkthrough.start("Com0l5", 15)
        w:stateChange(15):expectEnpc(YSHTOLA, QFLAG_REWARD):expectNoEnpc(THANCRED)
        w:talk(YSHTOLA):expectDelegate("processEvent_015"):ack()
            :expectDelegate("sqrwa"):ack()
            :expectCompleted(111405)
    end)
end)

describe("#995 Gcg303: the moogle's talk is the step", function()
    local ENIE   = 1001806
    local MOOGLE = 1001838

    it("SEQ_005: the moogle is armed and moves the quest to Enie's return", function()
        local w = walkthrough.start("Gcg303", 5)
        w:stateChange(5):expectEnpc(MOOGLE, QFLAG_TALK):expectEnpc(ENIE, QFLAG_NONE)
        w:talk(MOOGLE):expectDelegate("processEventMog"):ack():expectStartSequence(15)
        w:stateChange(15):expectEnpc(ENIE, QFLAG_TALK):expectEnpc(MOOGLE, QFLAG_NONE)
    end)

    it("old save at SEQ_010 (heard Enie first): the moogle still goes on", function()
        local w = walkthrough.start("Gcg303", 10)
        w:stateChange(10):expectEnpc(MOOGLE, QFLAG_TALK)
        w:talk(MOOGLE):expectDelegate("processEventMog"):ack():expectStartSequence(15)
    end)
end)

describe("#995 Gc?107: Hodder boards the Enterprise, for every nation", function()
    local HODDER  = 1002090
    local GREGORY = 1002046
    local CID     = 1001572

    for _, code in ipairs({ "Gcl107", "Gcg107", "Gcu107" }) do
        it(code .. " SEQ_050: Hodder's boarding menu; Cid stays named", function()
            local w = walkthrough.start(code, 50)
            w:stateChange(50):expectEnpc(HODDER, QFLAG_TALK):expectEnpc(CID, QFLAG_NONE)
                :expectNoEnpc(GREGORY)
            w:talk(HODDER):expectDelegate("processEventStewart"):answer(3)
            w:talk(CID):expectDelegate("processEventCid02"):ack()
        end)
    end
end)

describe("#995 Gcl302: Hasthwab gives and finishes it", function()
    local HASTHWAB = 1001064
    local HYLLFYR  = 1000215

    it("the offer is Hasthwab's", function()
        local w = walkthrough.start("Gcl302", 65535)
        w:stateChange(65535):expectEnpc(HASTHWAB, QFLAG_TALK):expectNoEnpc(HYLLFYR)
        w:talk(HASTHWAB):expectDelegate("processEventStart"):answer(1)
    end)

    -- A save that took it from Hyllfyr before #995 reports to Hasthwab.
    it("SEQ_010: Hasthwab takes the report", function()
        local w = walkthrough.start("Gcl302", 10)
        w:stateChange(10):expectEnpc(HASTHWAB, QFLAG_REWARD):expectNoEnpc(HYLLFYR)
        w:talk(HASTHWAB):expectDelegate("processEventClear"):ack()
            :expectDelegate("sqrwa"):ack()
            :expectCompleted(111418)
    end)
end)

describe("#995 Man2u0: F'lhaminn's sickroom", function()
    local FLHAMINN     = 1000842
    local NIELLEFRESNE = 1000037

    it("SEQ_015: the icon is F'lhaminn's; a talk to her plays the scene", function()
        local w = walkthrough.start("Man2u0", 15)
        w:stateChange(15):expectEnpc(FLHAMINN, QFLAG_TALK):expectEnpc(NIELLEFRESNE, QFLAG_NONE)
        w:talk(FLHAMINN):expectDelegate("processEvent050"):ack():expectStartSequence(20)
    end)

    it("SEQ_015: Niellefresne, in the same scene's cast, plays it too", function()
        local w = walkthrough.start("Man2u0", 15)
        w:talk(NIELLEFRESNE):expectDelegate("processEvent050"):ack():expectStartSequence(20)
    end)
end)

describe("#995 Com5u0: Bloisirant hears what you found before Aubrey", function()
    local AUBREY     = 1500198
    local BLOISIRANT = 1001150
    local FLAG_HEARD_BLOISIRANT = 0

    it("SEQ_015: Bloisirant first, then Aubrey's reward at SEQ_020", function()
        local w = walkthrough.start("Com5u0", 15)
        w:stateChange(15):expectEnpc(BLOISIRANT, QFLAG_TALK):expectEnpc(AUBREY, QFLAG_NONE)
        w:talk(AUBREY):expectNoProgress()
        w:talk(BLOISIRANT):expectDelegate("processEvent_020"):ack():expectStartSequence(20)
        w:stateChange(20):expectEnpc(AUBREY, QFLAG_REWARD):expectEnpc(BLOISIRANT, QFLAG_NONE)
        w:talk(BLOISIRANT):expectDelegate("processEvent_020_1"):ack()
        w:talk(AUBREY):expectDelegate("processEvent_025"):ack()
            :expectDelegate("sqrwa"):ack()
            :expectCompleted(111810)
    end)

    it("old save at SEQ_015 that already heard Bloisirant: Aubrey rewards", function()
        local w = walkthrough.start("Com5u0", 15)
        w:setFlag(FLAG_HEARD_BLOISIRANT)
        w:stateChange(15):expectEnpc(AUBREY, QFLAG_REWARD):expectEnpc(BLOISIRANT, QFLAG_NONE)
        w:talk(AUBREY):expectDelegate("processEvent_025"):ack()
            :expectDelegate("sqrwa"):ack()
            :expectCompleted(111810)
    end)
end)
