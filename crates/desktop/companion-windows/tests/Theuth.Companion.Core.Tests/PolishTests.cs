namespace Theuth.Companion.Core.Tests;

// Design 134 W6 polish: the failed-desk-turn receipt (item 7), toast activation (item 8), pause menu state (item 9).

// Design 134 W6 item 7: a failed desk turn ends the Ask bar's receipt (found live on build-B 2026-10-08 04:06 — every turn failed
// with a model resolver error while the receipt said "sent — waiting for the desk" forever).
public sealed class AskReplyFailureTests
{
    private const string Resolver = "model: Resolver error for model 'anthropic::claude-sonnet-4-5 (adapter: Anthropic)'. Cause: ApiKeyEnvNotFound { env_name: \"ANTHROPIC_API_KEY\" }";

    private static AskRouter Sent()
    {
        var r = new AskRouter();
        r.Resolved("desk", hub: true);
        r.Sent("desk");
        return r;
    }

    [Fact]
    public void TheErrorEventEndsTheReceiptWithTheFirstLineClipped()
    {
        var r = Sent();
        Assert.False(r.Observe(new ReplyEvent.Error("other", "noise"))); // another session's error is not ours
        Assert.True(r.Observe(new ReplyEvent.Error("desk", Resolver + "\nsecond line is not shown")));
        var reply = r.Reply!;
        Assert.True(reply.Finished && reply.Failed);
        var text = reply.FirstTwoLines;
        Assert.StartsWith("theuth couldn't reply — model: Resolver error for model 'anthropic::claude-sonnet-4-5", text, StringComparison.Ordinal);
        Assert.EndsWith("…", text, StringComparison.Ordinal);
        Assert.True(text.Length <= AskReply.FailedPrefix.Length + AskReply.FailedClip);
        Assert.DoesNotContain("second line", text, StringComparison.Ordinal);
        // The engine then publishes TurnFinished { stop_reason: "error" }: the finished reply stays as it is.
        Assert.False(r.Observe(new ReplyEvent.TurnFinished("desk", "error")));
        Assert.False(r.Observe(new ReplyEvent.TextDelta("desk", "late")));
        Assert.Equal(text, r.Reply!.FirstTwoLines);
    }

    [Fact]
    public void StopReasonErrorEndsTheReceiptEvenWithNothingStreamed()
    {
        var r = Sent();
        Assert.True(r.Observe(new ReplyEvent.TurnFinished("desk", "error")));
        Assert.True(r.Reply!.Finished && r.Reply.Failed);
        Assert.Equal("theuth couldn't reply — the desk's turn ended with an error", r.Reply.FirstTwoLines);
    }

    [Fact]
    public void CancelledTimedOutAndInterruptedEndTheReceipt()
    {
        var r = Sent();
        Assert.True(r.Observe(new ReplyEvent.TurnFinished("desk", "cancelled")));
        Assert.Equal("theuth couldn't reply — the turn was cancelled", r.Reply!.FirstTwoLines);
        r = Sent();
        Assert.True(r.Observe(new ReplyEvent.TextDelta("desk", "half an answer")));
        Assert.True(r.Observe(new ReplyEvent.TurnFinished("desk", "timed_out")));
        Assert.Equal("theuth couldn't reply — the turn was timed out", r.Reply!.FirstTwoLines); // the failure wins over the partial text
        r = Sent();
        Assert.True(r.Observe(new ReplyEvent.TurnFinished("desk", "interrupted")));
        Assert.True(r.Reply!.Failed);
        Assert.True(AskRouter.IsFailure("error") && AskRouter.IsFailure("cancelled") && AskRouter.IsFailure("timed_out") && AskRouter.IsFailure("interrupted"));
        Assert.False(AskRouter.IsFailure("end_turn") || AskRouter.IsFailure("stop") || AskRouter.IsFailure(null) || AskRouter.IsFailure("max_tokens"));
    }

    [Fact]
    public void ANormalReplyIsUnchanged()
    {
        var r = Sent();
        Assert.False(r.Observe(new ReplyEvent.TurnFinished("desk", "end_turn"))); // the steered-into turn: nothing streamed, not ours
        Assert.True(r.Observe(new ReplyEvent.TextDelta("desk", "On it — w3 owns crates/rpc\n")));
        Assert.True(r.Observe(new ReplyEvent.TurnFinished("desk", "end_turn")));
        var reply = r.Reply!;
        Assert.True(reply.Finished && !reply.Failed);
        Assert.Equal("On it — w3 owns crates/rpc", reply.FirstTwoLines);
        // Older decoders pass no stop reason: still a normal finish.
        r = Sent();
        Assert.True(r.Observe(new ReplyEvent.TextDelta("desk", "yes")));
        Assert.True(r.Observe(new ReplyEvent.TurnFinished("desk")));
        Assert.False(r.Reply!.Failed);
    }

    [Fact]
    public void TheWireShapeCarriesStopReasonAndMessage()
    {
        var finished = Theuth.Companion.Rpc.StreamDelta.Decode("{\"type\":\"TurnFinished\",\"session\":\"desk\",\"turn\":7,\"stop_reason\":\"error\",\"usage\":{},\"context\":12}"u8);
        Assert.Equal(("TurnFinished", "desk", "error"), (finished.Type, finished.Session, finished.StopReason));
        var error = Theuth.Companion.Rpc.StreamDelta.Decode("{\"type\":\"Error\",\"session\":\"desk\",\"turn\":7,\"message\":\"model: boom\"}"u8);
        Assert.Equal(("Error", "desk", "model: boom"), (error.Type, error.Session, error.Message));
        var delta = Theuth.Companion.Rpc.StreamDelta.Decode("{\"type\":\"TextDelta\",\"session\":\"desk\",\"text\":\"hi\"}"u8);
        Assert.True(delta.StopReason is null && delta.Message is null && delta.Text == "hi");
    }
}

// Design 134 W6 item 8: a process LAUNCHED by a toast click reads its own activation (GetActivatedEventArgs) — the mapping
// and the hold-until-refetch rule. Item 9: the Pause notifications ▸ check marks (the Mac menu's rule).
public sealed class ToastActivationTests
{
    private static Dictionary<string, string> Args(params (string K, string V)[] kv) => kv.ToDictionary(p => p.K, p => p.V, StringComparer.Ordinal);

    [Fact]
    public void ParseReadsActionBannerItemAndText()
    {
        var a = ToastActivation.Parse(Args(("action", "opt-2"), ("banner", "hire:1"), ("item", "hire:1"), ("kind", "question")), Args(("text", "  yes ")));
        Assert.Equal(new ToastActivation("opt-2", "hire:1", "hire:1", "yes"), a);
        Assert.Equal(1, a.OptionIndex);
        // A body tap carries no action: open; an empty text box is no text.
        var body = ToastActivation.Parse(Args(("banner", "b")), Args(("text", "   ")));
        Assert.Equal(("open", "b", null, null), (body.Action, body.Banner, body.Item, body.Text));
        Assert.Null(body.OptionIndex);
        Assert.True(ToastActivation.Parse(Args(("action", "later")), null).IsNoop);
    }

    [Fact]
    public void ALaunchedProcessHoldsEverythingButLaterUntilTheFirstRefetch()
    {
        var open = ToastActivation.Parse(Args(("action", "open"), ("banner", "hire:1")), null);
        Assert.True(open.HoldUntilRefetch(launched: true, refetchedOnce: false, itemCount: 0));   // the panel opens on the item once it exists
        Assert.False(open.HoldUntilRefetch(launched: true, refetchedOnce: true, itemCount: 3));
        Assert.False(open.HoldUntilRefetch(launched: false, refetchedOnce: false, itemCount: 0)); // a running instance opens at once (W3)
        var answer = ToastActivation.Parse(Args(("action", "opt-1"), ("item", "x")), null);
        Assert.True(answer.HoldUntilRefetch(launched: false, refetchedOnce: false, itemCount: 0));  // W3's relaunch rule, unchanged
        Assert.False(answer.HoldUntilRefetch(launched: false, refetchedOnce: false, itemCount: 2));
        Assert.True(answer.HoldUntilRefetch(launched: true, refetchedOnce: false, itemCount: 2));
        var later = ToastActivation.Parse(Args(("action", "later")), null);
        Assert.False(later.HoldUntilRefetch(launched: true, refetchedOnce: false, itemCount: 0));
    }
}

public sealed class PauseMenuTests
{
    private static readonly DateTimeOffset Now = new(2026, 10, 8, 4, 23, 0, TimeSpan.FromHours(1));
    private static readonly DateTimeOffset Tomorrow = new(2026, 10, 9, 0, 0, 0, TimeSpan.FromHours(1));

    [Fact]
    public void OffWhenNotPausedOrExpired()
    {
        Assert.Equal(PauseMenuState.Off, PauseMenu.State(null, Now, Tomorrow));
        Assert.Equal(PauseMenuState.Off, PauseMenu.State(Now.AddMinutes(-1), Now, Tomorrow));
        Assert.Equal("Pause notifications", PauseMenu.Title(null, Now));
    }

    [Fact]
    public void HourAndTomorrowFollowTheMacRule()
    {
        Assert.Equal(PauseMenuState.Hour, PauseMenu.State(Now.AddHours(1), Now, Tomorrow));
        Assert.Equal(PauseMenuState.Tomorrow, PauseMenu.State(Tomorrow, Now, Tomorrow));
        // Paused "for 1 hour" at 23:30 ends tomorrow but within the hour: still the hour row.
        var late = new DateTimeOffset(2026, 10, 8, 23, 30, 0, TimeSpan.FromHours(1));
        Assert.Equal(PauseMenuState.Hour, PauseMenu.State(late.AddHours(1), late, Tomorrow));
        Assert.Equal("Pause notifications (until 05:23)", PauseMenu.Title(Now.AddHours(1), Now));
    }
}
