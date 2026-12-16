using Theuth.Companion.Core;

namespace Theuth.Companion.Core.Tests;

/// <summary>01a24f13-a2b8 stage 3: the Mac waveform pill (PillController / PillPanel / PillView), pure.</summary>
public sealed class PillModelTests
{
    private static readonly DateTimeOffset Now = new(2026, 12, 7, 12, 0, 0, TimeSpan.Zero);
    private static PillContent C(string finals = "", string partial = "", string? status = null, bool rec = true) => new(PillMode.Agent, "theuth", finals, partial, status, null, rec);
    private static PillSnapshot Snap(bool open = true, bool live = false, AskVoiceMachine.StateKind voice = AskVoiceMachine.StateKind.Idle, bool rec = false,
        string text = "", string partial = "", string? status = null) => new(open, live, voice, rec, text, partial, status);

    // ---- placement (Mac PillPanel.centeredFrame) ----

    [Fact]
    public void Pill_PlacementIsBottomCentreOfWorkArea()
    {
        var r = PillPlacement.Frame(228, 76, new PillWorkArea(0, 0, 1920, 1040), 1.0);
        Assert.Equal(new PillFrame(846, 880, 228, 76), r); // x = 960 - 114; y = 1040 - (60 + 24) - 76
    }

    [Fact]
    public void Pill_PlacementScalesWithDpiAndGrowsUpward()
    {
        var r = PillPlacement.Frame(456, 152, new PillWorkArea(0, 0, 3840, 2080), 2.0);
        Assert.Equal(new PillFrame(1692, 1760, 456, 152), r);
        var taller = PillPlacement.Frame(228, 176, new PillWorkArea(0, 0, 1920, 1040), 1.0);
        Assert.Equal(880 - 100, taller.Y);
        Assert.Equal(1040 - 84, taller.Y + taller.Height);
    }

    [Fact]
    public void Pill_PlacementUsesWorkAreaOriginAndClampsToItsSides()
    {
        var r = PillPlacement.Frame(228, 76, new PillWorkArea(1920, 0, 3840, 1040), 1.0);
        Assert.Equal(1920 + 960 - 114, r.X);
        var tight = PillPlacement.Frame(228, 76, new PillWorkArea(0, 0, 300, 600), 1.0);
        Assert.True(tight.X >= 8 && tight.X + tight.Width <= 300 - 8 + 1);
        var tiny = PillPlacement.Frame(10, 10, new PillWorkArea(0, 0, 1920, 1040), 1.0);
        Assert.Equal(PillMetrics.CapsuleWidth, tiny.Width);
        Assert.Equal(PillMetrics.CapsuleHeight, tiny.Height);
    }

    // ---- text rules ----

    [Theory]
    [InlineData("hello", "world", "hello world")]
    [InlineData("hello ", "world", "hello world")]
    [InlineData("hello", " world", "hello world")]
    [InlineData("", "x", "x")]
    [InlineData("a", "", "a")]
    [InlineData("a", "\nb", "a\nb")]
    public void Pill_TranscriptJoinsFinalsAndPartialLikeTheMac(string finals, string partial, string expected) =>
        Assert.Equal(expected, PillText.Join(finals, partial));

    [Theory]
    [InlineData("mic lost", true)]
    [InlineData("Microphone blocked", true)]
    [InlineData("couldn't start the microphone", true)]
    [InlineData("listening\u2026", false)]
    [InlineData("finishing\u2026", false)]
    [InlineData("sending\u2026", false)]
    [InlineData("mic changed \u2192 Yeti", false)]
    [InlineData("", false)]
    [InlineData(null, false)]
    public void Pill_ErrorStatusIsAFaultNotProgress(string? status, bool error) => Assert.Equal(error, PillText.IsError(status));

    // ---- presenter: which view the Ask bar's state gets ----

    [Fact]
    public void Pill_ClosedAskBarIsHidden() => Assert.Equal(PillView.Hidden, PillPresenter.Decide(Snap(open: false, live: true)).View);

    [Fact]
    public void Pill_VoicePressIsPassiveAndNotYetRecording()
    {
        var p = PillPresenter.Decide(Snap(voice: AskVoiceMachine.StateKind.Pressed));
        Assert.Equal(PillView.Passive, p.View);
        Assert.False(p.Content.Recording);
    }

    [Fact]
    public void Pill_LiveDictationShowsTranscriptAndRecordingWaveform()
    {
        var p = PillPresenter.Decide(Snap(live: true, voice: AskVoiceMachine.StateKind.Recording, rec: true, text: "hello", partial: "wor", status: "listening\u2026"));
        Assert.Equal(PillView.Passive, p.View);
        Assert.True(p.Content.Recording);
        Assert.Equal("hello", p.Content.Finals);
        Assert.Equal("wor", p.Content.Partial);
        Assert.Equal("listening\u2026", p.Content.Status);
        Assert.Null(p.Content.Error);
    }

    [Fact]
    public void Pill_StoppingStaysPassiveButStopsRecording()
    {
        var p = PillPresenter.Decide(Snap(live: true, voice: AskVoiceMachine.StateKind.Stopping, rec: true, status: "finishing\u2026"));
        Assert.Equal(PillView.Passive, p.View);
        Assert.False(p.Content.Recording);
    }

    [Fact]
    public void Pill_OpenAndIdleIsTheTypedInputView()
    {
        var p = PillPresenter.Decide(Snap(text: "draft"));
        Assert.Equal(PillView.Typing, p.View);
        Assert.False(p.Content.Recording);
    }

    [Fact]
    public void Pill_DeviceLostShowsTheWarningRowNotAStatus()
    {
        var p = PillPresenter.Decide(Snap(live: true, voice: AskVoiceMachine.StateKind.Recording, rec: true, status: "mic lost"));
        Assert.Equal("mic lost", p.Content.Error);
        Assert.Null(p.Content.Status);
    }

    // ---- state machine (Mac PillController) ----

    [Fact]
    public void Pill_ShowMakesItPassiveAndEndsTyping()
    {
        var m = new PillStateMachine();
        m.BeginTyping("", "abc");
        m.Show(C("hi"));
        Assert.Equal(PillView.Passive, m.View);
        Assert.Equal("", m.TypingText);
        Assert.Equal("hi", m.Content.Finals);
    }

    [Fact]
    public void Pill_UpdateIgnoresHiddenAndEqualContent()
    {
        var m = new PillStateMachine();
        Assert.False(m.Update(C("a")));
        m.Show(C("a"));
        Assert.False(m.Update(C("a")));
        Assert.True(m.Update(C("ab")));
        Assert.Equal("ab", m.Content.Finals);
    }

    [Fact]
    public void Pill_BeginTypingDefaultsThePlaceholderAndStopsTheWaveform()
    {
        var m = new PillStateMachine();
        m.Show(C(rec: true));
        m.BeginTyping("");
        Assert.Equal(PillView.Typing, m.View);
        Assert.Equal(PillMetrics.DefaultPlaceholder, m.Placeholder);
        Assert.False(m.Content.Recording);
        m.BeginTyping("Reply\u2026", "x");
        Assert.Equal("Reply\u2026", m.Placeholder);
        Assert.Equal("x", m.TypingText);
    }

    [Fact]
    public void Pill_ReturnSendsTheTrimmedTextAndSaysSending()
    {
        var m = new PillStateMachine();
        m.BeginTyping("");
        m.TypingEdited("  hello there \n");
        Assert.Equal("hello there", m.CommitTyping());
        Assert.Equal(PillView.Passive, m.View);
        Assert.Equal(PillMetrics.Sending, m.Content.Status);
        Assert.Equal("", m.TypingText);
    }

    [Fact]
    public void Pill_ReturnOnEmptyTextDoesNothing()
    {
        var m = new PillStateMachine();
        m.BeginTyping("");
        m.TypingEdited("   ");
        Assert.Null(m.CommitTyping());
        Assert.Equal(PillView.Typing, m.View);
        Assert.Null(new PillStateMachine().CommitTyping());
    }

    [Fact]
    public void Pill_EscapeWhileTypingDismissesButOtherwiseIsNotHandled()
    {
        var m = new PillStateMachine();
        m.Show(C());
        Assert.False(m.HandleEscape());
        Assert.Equal(PillView.Passive, m.View);
        m.BeginTyping("");
        Assert.True(m.HandleEscape());
        Assert.Equal(PillView.Hidden, m.View);
    }

    [Fact]
    public void Pill_DismissAfterAFewSecondsAndALaterShowCancelsIt()
    {
        var m = new PillStateMachine();
        m.Show(C());
        m.Dismiss(PillMetrics.DoneDismiss, Now);
        Assert.False(m.Tick(Now + TimeSpan.FromMilliseconds(500)));
        Assert.True(m.Tick(Now + PillMetrics.DoneDismiss));
        Assert.Equal(PillView.Hidden, m.View);

        m.Show(C());
        m.Dismiss(PillMetrics.ErrorDismiss, Now);
        m.Show(C("again"));
        Assert.False(m.Tick(Now + TimeSpan.FromMinutes(1)));
        Assert.Equal(PillView.Passive, m.View);
    }

    [Fact]
    public void Pill_DismissWithoutDelayHidesAtOnce()
    {
        var m = new PillStateMachine();
        m.Show(C());
        m.Dismiss(TimeSpan.Zero, Now);
        Assert.Equal(PillView.Hidden, m.View);
    }

    [Fact]
    public void Pill_ApplyFollowsTheAskBarThroughAWholeDictation()
    {
        var m = new PillStateMachine();
        Assert.False(m.Apply(PillPresenter.Decide(Snap(open: false))));
        Assert.True(m.Apply(PillPresenter.Decide(Snap(voice: AskVoiceMachine.StateKind.Pressed))));
        Assert.Equal(PillView.Passive, m.View);
        Assert.True(m.Apply(PillPresenter.Decide(Snap(live: true, voice: AskVoiceMachine.StateKind.Recording, rec: true, text: "hi"))));
        Assert.True(m.Content.Recording);
        Assert.False(m.Apply(PillPresenter.Decide(Snap(live: true, voice: AskVoiceMachine.StateKind.Recording, rec: true, text: "hi"))));
        Assert.True(m.Apply(PillPresenter.Decide(Snap(text: "hi there"))));
        Assert.Equal(PillView.Typing, m.View);
        Assert.Equal("hi there", m.TypingText);
        Assert.False(m.Apply(PillPresenter.Decide(Snap(text: "hi there"))));
        Assert.True(m.Apply(PillPresenter.Decide(Snap(open: false))));
        Assert.Equal(PillView.Hidden, m.View);
    }

    [Fact]
    public void Pill_ApplyLeavesAPendingDismissToItsTimer()
    {
        var m = new PillStateMachine();
        m.Show(C(status: PillMetrics.Sending));
        m.Dismiss(PillMetrics.DoneDismiss, Now);
        m.Apply(PillPresenter.Decide(Snap(open: false)));
        Assert.Equal(PillView.Passive, m.View);
        Assert.True(m.Tick(Now + PillMetrics.DoneDismiss));
    }

    // ---- Lane 2: PillPresenter across all 3 modes (Dictation, Agent, Point) + passive Esc ----

    [Fact]
    public void PillPresenter_DictationModeCoversListeningPolishingFinishingDoneAndError()
    {
        var hidden = PillPresenter.Decide(new DictationPillSnapshot(DictationPillPhase.Hidden, "Dictating into Notepad"));
        Assert.Equal(PillView.Hidden, hidden.View);
        Assert.Equal(PillMode.Dictation, hidden.Content.Mode);

        var listening = PillPresenter.Decide(new DictationPillSnapshot(DictationPillPhase.Listening, "Dictating into Notepad", "hello", "world"));
        Assert.Equal(PillView.Passive, listening.View);
        Assert.Equal(PillMode.Dictation, listening.Content.Mode);
        Assert.True(listening.Content.Recording);
        Assert.Equal("hello", listening.Content.Finals);
        Assert.Equal("world", listening.Content.Partial);
        Assert.Equal(PillMetrics.Listening, listening.Content.Status);

        var polishing = PillPresenter.Decide(new DictationPillSnapshot(DictationPillPhase.Polishing, "Dictating into Notepad", "hello world"));
        Assert.Equal(PillView.Passive, polishing.View);
        Assert.False(polishing.Content.Recording);
        Assert.Equal(PillMetrics.Polishing, polishing.Content.Status);

        var finishing = PillPresenter.Decide(new DictationPillSnapshot(DictationPillPhase.Finishing, "Dictating into Notepad", "hello world"));
        Assert.Equal(PillView.Passive, finishing.View);
        Assert.Equal(PillMetrics.Finishing, finishing.Content.Status);
        Assert.False(finishing.Content.Recording);

        var done = PillPresenter.Decide(new DictationPillSnapshot(DictationPillPhase.Done, "Dictating into Notepad", Status: "✓ 2 lines into Notepad"));
        Assert.Equal(PillView.Passive, done.View);
        Assert.Equal("✓ 2 lines into Notepad", done.Content.Status);
        Assert.False(done.Content.Recording);
        Assert.Null(done.Content.Error);

        var err = PillPresenter.Decide(new DictationPillSnapshot(DictationPillPhase.Error, "Dictating into Notepad", Error: "Nothing to type into — button"));
        Assert.Equal(PillView.Passive, err.View);
        Assert.Equal("Nothing to type into — button", err.Content.Error);
        Assert.Null(err.Content.Status);
        Assert.False(err.Content.Recording);
    }

    [Fact]
    public void PillPresenter_PointModeCoversListeningSendingDoneAndError()
    {
        var hidden = PillPresenter.Decide(new PointPillSnapshot(PointPillPhase.Hidden, PillMetrics.PointLabel));
        Assert.Equal(PillView.Hidden, hidden.View);
        Assert.Equal(PillMode.Point, hidden.Content.Mode);

        var listening = PillPresenter.Decide(new PointPillSnapshot(PointPillPhase.Listening, PillMetrics.PointLabel, "what is", "this"));
        Assert.Equal(PillView.Passive, listening.View);
        Assert.Equal(PillMode.Point, listening.Content.Mode);
        Assert.True(listening.Content.Recording);
        Assert.Equal("what is", listening.Content.Finals);
        Assert.Equal("this", listening.Content.Partial);
        Assert.Equal(PillMetrics.Listening, listening.Content.Status);

        var sending = PillPresenter.Decide(new PointPillSnapshot(PointPillPhase.Sending, PillMetrics.PointLabel, "what is this"));
        Assert.Equal(PillView.Passive, sending.View);
        Assert.False(sending.Content.Recording);
        Assert.Equal(PillMetrics.Sending, sending.Content.Status);

        var done = PillPresenter.Decide(new PointPillSnapshot(PointPillPhase.Done, PillMetrics.PointLabel, Status: "Nothing recognized"));
        Assert.Equal(PillView.Passive, done.View);
        Assert.Equal("Nothing recognized", done.Content.Status);
        Assert.Null(done.Content.Error);

        var err = PillPresenter.Decide(new PointPillSnapshot(PointPillPhase.Error, PillMetrics.PointLabel, Error: "disconnected"));
        Assert.Equal(PillView.Passive, err.View);
        Assert.Equal("disconnected", err.Content.Error);
        Assert.Null(err.Content.Status);
    }

    [Fact]
    public void Pill_CancelPassiveDismissesPassiveOnlyAndSeparatorSplitsTwoToneTranscript()
    {
        var m = new PillStateMachine();
        Assert.False(m.CancelPassive());
        m.Show(C("spoken", "partial"));
        Assert.True(m.CancelPassive());
        Assert.Equal(PillView.Hidden, m.View);
        m.BeginTyping("", "draft");
        Assert.False(m.CancelPassive());
        Assert.Equal(PillView.Typing, m.View);

        Assert.Equal(" ", PillText.Separator("hello", "world"));
        Assert.Equal("", PillText.Separator("hello ", "world"));
        Assert.Equal("", PillText.Separator("", "world"));
    }
}