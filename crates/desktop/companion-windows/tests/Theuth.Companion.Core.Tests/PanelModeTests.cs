using Theuth.Companion.Core;
using Theuth.Companion.Rpc;
using Xunit;

namespace Theuth.Companion.Core.Tests;

/// <summary>01a24f13-a2b8 stage 2: the panel mode state machine, the rail item to mode map, broadcast rules and the FinishedAt age.</summary>
public sealed class PanelModeTests
{
    private static SessionSummary S(string id, bool running = false, string? parent = null, bool archived = false) =>
        new() { Id = id, Title = id, Running = running, Parent = parent, Archived = archived };

    [Fact]
    public void PanelMode_EscClosesPanelFromAnyModeAndResetsToInbox()
    {
        foreach (var open in new Func<PanelModeState, bool>[] { s => s.OpenChat("c1"), s => s.OpenNewChat(null), s => s.OpenBroadcast() })
        {
            var st = new PanelModeState();
            open(st);
            var r = st.Esc();
            Assert.Equal(PanelKeyAction.Close, r.Action);
            Assert.True(r.ReturnFocus);
            Assert.False(st.IsOpen);
            Assert.Equal(PanelMode.Inbox, st.Mode);
        }
    }

    [Fact]
    public void PanelMode_NewChatCarriesProject()
    {
        var st = new PanelModeState();
        Assert.True(st.OpenNewChat("Theuth"));
        Assert.Equal("Theuth", st.Mode.Project);
        Assert.False(st.OpenNewChat("Theuth")); // same mode again toggles shut
        Assert.True(st.OpenNewChat("Home"));
        Assert.True(st.OpenNewChat(null));
        Assert.Null(st.Mode.Project);
        st.NewChatSent("s9");
        Assert.Equal(PanelMode.Chat("s9"), st.Mode);
    }

    [Fact]
    public void PanelMode_CtrlOOpensTheSessionInChatModeOnly()
    {
        var st = new PanelModeState();
        st.OpenBroadcast();
        Assert.Equal(PanelKeyAction.None, st.CtrlO().Action);
        st.OpenChat("c7");
        var r = st.CtrlO();
        Assert.Equal((PanelKeyAction.OpenSession, "c7", false), (r.Action, r.SessionId, r.ReturnFocus));
        Assert.False(st.IsOpen);
    }

    [Fact]
    public void PanelMode_BroadcastNeedsRecipientsAndText()
    {
        Assert.False(BroadcastRules.CanSend("hi", 0, false));
        Assert.False(BroadcastRules.CanSend("  ", 3, false));
        Assert.False(BroadcastRules.CanSend("hi", 3, true));
        Assert.True(BroadcastRules.CanSend(" hi ", 1, false));
    }

    [Fact]
    public void PanelMode_BroadcastCountsRootsAndRunningRoots()
    {
        var sessions = new[] { S("a", running: true), S("b"), S("c", parent: "a", running: true), S("d", archived: true) };
        var none = Array.Empty<AgentInfo>();
        Assert.Equal(2, BroadcastRules.EstimateRecipients(sessions, none, BroadcastTarget.Roots));
        Assert.Equal(1, BroadcastRules.EstimateRecipients(sessions, none, BroadcastTarget.Running));
        Assert.Equal("1 chat matched \u00b7 Esc close", BroadcastRules.Footer(1));
        Assert.Equal("3 sent", BroadcastRules.ReceiptText(3));
    }

    [Fact]
    public void RailItems_BroadcastOpensBroadcastMode()
    {
        Assert.Equal(PanelMode.Broadcast, PanelModeState.ModeForRailItem("broadcast"));
        Assert.Equal(PanelMode.NewChat(null), PanelModeState.ModeForRailItem("newChat"));
        Assert.Null(PanelModeState.ModeForRailItem("inbox"));
        Assert.Null(PanelModeState.ModeForRailItem("agents"));
    }

    [Fact]
    public void SessionSummary_UpdatedAtWinsForAge_FinishedAtOnlyFeedsLastFinished() // a2b8 stage 3 fix 4 (was ..._FinishedAtWinsForAge): Mac RailPillsModel.swift:302,328 ages a row from updatedAt ?? lastFinished
    {
        var now = new DateTimeOffset(2026, 12, 7, 12, 0, 0, TimeSpan.Zero);
        var s = new SessionSummary { Id = "a", Title = "t", Running = true, UpdatedAt = now.AddHours(-2), FinishedAt = now.AddMinutes(-5) };
        var model = RailItemsModel.Derive(0, 0, Array.Empty<RailAttentionFact>(), new[] { s }, Array.Empty<AgentInfo>(), Array.Empty<ProjectStyle>(), now);
        var row = model.Item("active")!.Popover!.Rows.Single();
        Assert.Equal("2h", row.Age);
    }

    [Fact]
    public void PanelModel_OrderSortsUrgentHigherRankFirstWithinGroup()
    {
        var now = new DateTimeOffset(2026, 12, 7, 12, 0, 0, TimeSpan.Zero);
        ulong Ms(int minsAgo) => (ulong)now.AddMinutes(-minsAgo).ToUnixTimeMilliseconds();
        var items = new[]
        {
            new AttentionItem { Id = "normal-old", Kind = AttentionKind.FromRaw("ask"), Session = "s1", Rank = 2, WaitingSinceMs = Ms(10), AtMs = Ms(10), Title = "Normal old" },
            new AttentionItem { Id = "urgent-new", Kind = AttentionKind.FromRaw("ask"), Session = "s2", Rank = 4, WaitingSinceMs = Ms(1), AtMs = Ms(1), Title = "Urgent new" },
            new AttentionItem { Id = "urgent-old", Kind = AttentionKind.FromRaw("approval"), Session = "s3", Rank = 4, WaitingSinceMs = Ms(5), AtMs = Ms(5), Title = "Urgent old" },
            new AttentionItem { Id = "done-high", Kind = AttentionKind.FromRaw("finished"), Session = "s4", Rank = 4, WaitingSinceMs = Ms(20), AtMs = Ms(20), Title = "Finished high" },
            new AttentionItem { Id = "done-low", Kind = AttentionKind.FromRaw("finished"), Session = "s5", Rank = 1, WaitingSinceMs = Ms(30), AtMs = Ms(30), Title = "Finished low" },
        };
        var ordered = PanelModel.Order(items);
        Assert.Equal(new[] { "urgent-old", "urgent-new", "normal-old", "done-high", "done-low" }, ordered.Select(i => i.Id).ToArray());
    }

    [Fact]
    public void CardAnatomy_PropagatesIfWrongFromPacket()
    {
        var item = new AttentionItem
        {
            Id = "a1",
            Kind = AttentionKind.FromRaw("decision"),
            Session = "s1",
            Title = "Run migration",
            Decision = "d1",
            AtMs = 1_700_000_000_000UL,
        };
        var packet = new Packet
        {
            Key = "p1",
            Task = "t1",
            Summary = "Apply schema v4",
            IfWrong = "Will require manual rollback of table users.",
        };
        var card = Card.Make(item, packet: packet);
        Assert.Equal("Will require manual rollback of table users.", card.IfWrong);
        var anatomy = CardAnatomyModel.Make(card, position: 1, count: 1, agent: null, session: null, context: null, now: DateTimeOffset.UtcNow);
        Assert.Equal("Will require manual rollback of table users.", anatomy.IfWrong);
    }
}

