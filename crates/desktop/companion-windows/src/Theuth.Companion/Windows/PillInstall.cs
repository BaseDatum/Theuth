using System.Text.Json;
using Microsoft.UI.Dispatching;
using Theuth.Companion.AskBar;
using Theuth.Companion.Core;
using Theuth.Companion.Rpc;
using Theuth.Companion.Voice;

namespace Theuth.Companion.Ui;

/// <summary>The unified pill is the Ask bar's default surface (matching macOS): Show/Hide drive <see cref="PillWindow"/>, while microphone and deep links stay on the inner surface.</summary>
internal sealed class PillAskSurface(IAskBarSurface inner, PillWindow pill) : IAskBarSurface
{
    /// <summary>The model's IsOpen change reaches the pill through <see cref="PillInstall.Bind"/>; showing is its decision (hidden / passive / typing).</summary>
    public void Show(bool activate) { }

    public void Hide(bool returnFocus) => pill.HideNow(returnFocus);

    public Task<string?> StartMicrophoneAsync() => inner.StartMicrophoneAsync();

    public void StopMicrophone() => inner.StopMicrophone();

    public void CancelMicrophone() => inner.CancelMicrophone();

    public void OpenUrl(Uri url) => inner.OpenUrl(url);
}

internal static class PillInstall
{
    /// <summary>The single shared bottom-centre voice pill across Dictation, Agent, and Point.</summary>
    public static PillWindow? Current { get; private set; }

    /// <summary>Create (or return) the unified <see cref="PillWindow"/> — always enabled by default across all 3 voice modes.</summary>
    public static PillWindow Ensure() => Current ??= new PillWindow();

    /// <summary>Backwards-compatible entry point (always creates the unified pill now, not gated on <c>--rail-capsule</c>).</summary>
    public static PillWindow TryCreate() => Ensure();

    public static void Bind(PillWindow pill, AskBarModel model, Store store, DispatcherQueue dispatcher)
    {
        var bridge = new PillAskCardBridge(pill, model, store, dispatcher);
        void Sync()
        {
            if (bridge.SuppressPillSync && !model.Recording && model.VoiceState.Kind == AskVoiceMachine.StateKind.Idle && !model.Live) return;
            pill.Apply(new PillSnapshot(model.IsOpen, model.Live, model.VoiceState.Kind, model.Recording, model.Text, model.Partial, model.Status), model.Level);
        }
        model.PropertyChanged += (_, _) => Sync();
        pill.Submitted += text =>
        {
            bridge.NoteAskSubmitted(text);
            model.FieldEdited(text);
            model.Submit();
        };
        pill.TypingChanged += text => model.FieldEdited(text);
        pill.Cancelled += () => model.Close(returnFocus: true);
        pill.Dismissed += () =>
        {
            if (model.IsOpen && model.VoiceState.Kind == AskVoiceMachine.StateKind.Idle) model.Close(returnFocus: false);
        };
        Log.Write("pill: bound to AskBarModel + AnswerCardWindow (unified voice HUD)");
        RunProbe(pill, dispatcher);
    }

    /// <summary>
    /// Routes Ask replies submitted via <see cref="PillWindow"/> into <see cref="AnswerCardWindow"/> with streaming Markdown,
    /// <see cref="ThinkingSection"/>, auto-expanded prose replies, tool chips, follow-ups, <c>Ctrl+L</c> history, spoken-reply stop,
    /// and <see cref="SpokenApproval"/> for <see cref="CardSource.Ask"/> turns.
    /// </summary>
    private sealed class PillAskCardBridge
    {
        private const ulong EnterApproveGuardMs = 500;

        private readonly PillWindow pill;
        private readonly AskBarModel model;
        private readonly Store store;
        private readonly DispatcherQueue dispatcher;
        private readonly AnswerCardState card = new();
        private readonly AnswerCardList history = new();
        private readonly DateTimeOffset epoch = DateTimeOffset.Now;
        private readonly DispatcherQueueTimer doneTimer;
        private readonly DispatcherQueueTimer listenTimer;
        private readonly VoiceRecorder approvalRecorder;

        private AnswerCardWindow? window;
        private int windowGen;
        private bool active;
        private bool awaitingReply;
        private bool userCollapsed;
        private string lastQuestion = "";
        private string? session;
        private Receipt? picked;
        private CommandApprovalBox? approval;
        private ApprovalListen? listen;
        private string? listenDictation;

        public bool SuppressPillSync { get; private set; }

        public PillAskCardBridge(PillWindow pill, AskBarModel model, Store store, DispatcherQueue dispatcher)
        {
            this.pill = pill;
            this.model = model;
            this.store = store;
            this.dispatcher = dispatcher;
            doneTimer = dispatcher.CreateTimer();
            doneTimer.IsRepeating = false;
            doneTimer.Tick += (_, _) => OnDoneTimer();
            listenTimer = dispatcher.CreateTimer();
            listenTimer.IsRepeating = false;
            listenTimer.Tick += (_, _) => CloseListen($"{SpokenApproval.ListenSeconds} s with no answer");
            approvalRecorder = new VoiceRecorder(dispatcher);
            approvalRecorder.OnChunk = OnApprovalChunk;
            approvalRecorder.OnFailed = why => dispatcher.TryEnqueue(() => CloseListen($"mic failed: {why}"));

            store.PropertyChanged += OnStoreChanged;
            store.EventReceived += OnStreamEvent;
            store.DictationWire += OnDictationWire;
            store.Speaker.Changed += OnSpeakerChanged;
        }

        private ulong Now => (ulong)Math.Max(0, (DateTimeOffset.Now - epoch).TotalMilliseconds);

        public void NoteAskSubmitted(string text)
        {
            lastQuestion = text.Trim();
            awaitingReply = true;
            SuppressPillSync = false;
        }

        private void OnStoreChanged(object? sender, System.ComponentModel.PropertyChangedEventArgs e)
        {
            if (e.PropertyName != nameof(StoreModel.Receipt)) return;
            var receipt = store.Receipt;
            if (receipt is StoreModel.ReceiptRow.Holding { Held.Action: CardAction.AskTheuth ask })
            {
                // Voice dictation landed into the 3 s hold: mark awaiting reply and close the typing pill cleanly when commit fires.
                var firstLine = ask.Text.Split('\n')[0].Trim();
                if (firstLine.Length > 0) lastQuestion = firstLine;
                awaitingReply = true;
                return;
            }
            if (receipt is StoreModel.ReceiptRow.Undone)
            {
                awaitingReply = false;
                return;
            }
            if (!awaitingReply && !active) return;

            if (receipt is StoreModel.ReceiptRow.Reply r)
            {
                if (!active)
                {
                    StartCard(r.Session);
                }
                else if (r.Session is not null)
                {
                    session = r.Session;
                    card.Session = r.Session;
                }
                UpdateFromReply(r);
            }
            else if (receipt is StoreModel.ReceiptRow.Failed f)
            {
                awaitingReply = false;
                if (!active) StartCard(store.Ask.Router.DeskSession);
                card.Failed(f.Error, Now);
                RenderCard();
            }
        }

        private void StartCard(string? deskSession)
        {
            awaitingReply = false;
            active = true;
            userCollapsed = false;
            picked = null;
            history.Close();
            approval = null;
            CloseListen("new ask");
            session = deskSession;

            SuppressPillSync = true;
            pill.HideMode(PillMode.Agent);
            if (model.IsOpen && model.VoiceState.Kind == AskVoiceMachine.StateKind.Idle) model.Close(returnFocus: false);
            SuppressPillSync = false;

            card.Begin(CardSource.Ask, Now);
            card.Session = deskSession;
            if (lastQuestion.Length > 0) card.FinalText(lastQuestion, Now);
            card.TurnStarted(Now);

            var w = EnsureWindow();
            windowGen = w.Begin("ask");
            w.Present(windowGen, BuildContent(), expanded: card.Expanded);
            w.TakeKey();
        }

        private void UpdateFromReply(StoreModel.ReceiptRow.Reply r)
        {
            var prev = card.Latest.Answer;
            var next = r.Markdown;
            if (next.Length > 0 && next != prev)
            {
                if (next.StartsWith(prev, StringComparison.Ordinal))
                    card.TextDelta(next[prev.Length..], Now);
                else
                {
                    // Replaced by transcript catch-up: rebuild answer cleanly
                    card.Begin(CardSource.Ask, Now, followUp: false);
                    card.Session = r.Session ?? session;
                    if (lastQuestion.Length > 0) card.FinalText(lastQuestion, Now);
                    card.TurnStarted(Now);
                    card.TextDelta(next, Now);
                }
            }
            if (!r.Streaming && !card.Finished && r.Markdown.Length > 0)
            {
                card.TurnFinished("end_turn", Now);
            }
            if (!userCollapsed && next.Length > 0)
            {
                var verdict = !r.Streaming ? CommandCard.ParseVerdict(next) : (ParsedVerdict?)null;
                card.ApplyReplyShape(next, !r.Streaming, verdict);
            }
            RenderCard(r.Thinking, r.Streaming);
            ArmDone();
        }

        private void OnStreamEvent(string type, byte[] json)
        {
            if (!active) return;
            if (type == "ApprovalResolved" && approval is not null)
            {
                if (CommandCard.FromEvent(type, json, session ?? "", Now) is CommandInput.ApprovalResolved resolved && resolved.Id == approval.Id)
                {
                    approval = null;
                    card.ApprovalOpen = false;
                    CloseListen("approval resolved");
                    RenderCard();
                    ArmDone();
                }
                return;
            }
            if (session is null) return;
            if (type is "ToolCallStarted" or "ToolCallFinished" or "ApprovalRequested")
            {
                var ev = CommandCard.FromEvent(type, json, session, Now);
                switch (ev)
                {
                    case CommandInput.ToolStarted ts:
                        card.ToolStarted(ts.CallId, ts.Tool);
                        RenderCard();
                        break;
                    case CommandInput.ToolFinished tf:
                        card.ToolFinished(tf.CallId, tf.IsError);
                        RenderCard();
                        break;
                    case CommandInput.ApprovalRequested ap when SpokenApproval.EnabledFor(CardSource.Ask):
                        approval = new CommandApprovalBox(ap.Id, ap.Tool, CommandCard.Clip(ap.Target, CommandCard.PurposeMax), ap.Risk, ap.AtMs);
                        card.ApprovalOpen = true;
                        Log.Write($"ask-card: approval requested {ap.Id} ({ap.Target}) — opening spoken approval listen");
                        RenderCard();
                        window?.TakeKey();
                        _ = StartListenAsync(ap.Id);
                        break;
                }
            }
        }

        private async Task StartListenAsync(string approvalId)
        {
            if (listen is not null || model.Automated) return;
            listen = new ApprovalListen(approvalId, Now);
            listenTimer.Interval = TimeSpan.FromMilliseconds(SpokenApproval.ListenSeconds * 1000 + 50);
            listenTimer.Start();
            string id;
            try
            {
                id = await store.Client.DictationStartAsync(AskAudio.SampleRate, new DictationOpts { Surface = Surface.Companion, Destination = Destination.AgentPrompt });
            }
            catch (Exception e)
            {
                Log.Write($"ask-card: approval listen dictation_start failed ({e.Message}) — keys/buttons still answer");
                dispatcher.TryEnqueue(() => { if (listen?.ApprovalId == approvalId) { listen = null; listenTimer.Stop(); } });
                return;
            }
            var mic = await approvalRecorder.StartAsync();
            dispatcher.TryEnqueue(() =>
            {
                if (listen is not { } l || l.ApprovalId != approvalId || l.Closed)
                {
                    approvalRecorder.Cancel();
                    _ = store.Dictation.StopAsync(id).ContinueWith(_ => { }, TaskScheduler.Default);
                    return;
                }
                listenDictation = id;
                if (mic is { } err)
                {
                    Log.Write($"ask-card: approval listen mic error: {err}");
                    CloseListen("no microphone");
                    return;
                }
                Log.Write($"ask-card: approval listen open — dictation {id}, {SpokenApproval.ListenSeconds} s, say “yes” / “no”");
            });
        }

        private void OnApprovalChunk(short[] pcm)
        {
            if (listenDictation is { } lid)
                _ = store.Dictation.AudioAsync(lid, pcm).ContinueWith(_ => { }, TaskScheduler.Default);
        }

        private void OnDictationWire(string json)
        {
            if (listen is not { } l || listenDictation is not { } lid) return;
            DictationEvent w;
            try { w = DictationEvent.Decode(System.Text.Encoding.UTF8.GetBytes(json)); }
            catch (Exception) { return; }
            if (w.Id != lid) return;
            if (w.Type == "DictationText" && w.IsFinal == true)
            {
                var heard = w.Text ?? "";
                var decision = l.Final(heard, Now);
                Log.Write($"ask-card: approval listen heard “{heard}” → {(decision is { } d ? d.RawValue() : "no match")}");
                if (decision is { } dd)
                {
                    AnswerApproval(dd, "voice");
                    CloseListen("answered by voice");
                }
                else if (SpokenApproval.Words(heard).Count > 0 && approval is { Answered: null } box)
                {
                    approval = box with { Line = SpokenApproval.DidntCatch };
                    RenderCard();
                }
            }
            else if (w.Type == "DictationFinished")
            {
                CloseListen("dictation ended");
            }
        }

        private void AnswerApproval(Decision decision, string via)
        {
            if (approval is not { Answered: null } box) return;
            if (via == "enter" && Now < box.AtMs + EnterApproveGuardMs) return;
            approval = box with { Answered = decision, Line = null };
            CloseListen($"answered via {via}");
            RenderCard();
            Log.Write($"ask-card: resolve_approval({box.Id}, {decision.RawValue()}) via {via}");
            _ = store.Client.ResolveApprovalAsync(box.Id, decision).ContinueWith(_ => { }, TaskScheduler.Default);
        }

        private void CloseListen(string why)
        {
            listenTimer.Stop();
            if (listen is null && listenDictation is null) return;
            listen?.Close();
            listen = null;
            if (listenDictation is { } id)
            {
                listenDictation = null;
                approvalRecorder.Cancel();
                _ = store.Dictation.StopAsync(id).ContinueWith(_ => { }, TaskScheduler.Default);
            }
            Log.Write($"ask-card: approval listen closed ({why})");
        }

        private void OnSpeakerChanged()
        {
            if (!active) return;
            bool ours = store.Speaker.Speaking is { Source: SpeechSource.Ask } cur && cur.Session == session;
            if (ours && !card.Speaking) card.SpeechStarted(Now);
            else if (!ours && card.Speaking) card.SpeechEnded(Now);
            else return;
            RenderCard();
            ArmDone();
        }

        private AnswerCardWindow EnsureWindow()
        {
            if (window is { } w) return w;
            w = window = AnswerCardWindow.Shared();
            w.KeyIntent += OnCardKey;
            w.ActionInvoked += (gen, id) =>
            {
                if (gen != windowGen || !active) return;
                if (id is "approve" or "deny") AnswerApproval(id == "approve" ? Decision.Allow : Decision.Deny, "click");
                else if (id.StartsWith("pick:", StringComparison.Ordinal) && int.TryParse(id[5..], out int row))
                {
                    if (history.Pick(row) is { } r) { picked = r; RenderCard(); }
                }
            };
            w.FollowUpSubmitted += (gen, text) =>
            {
                if (gen != windowGen || !active) return;
                lastQuestion = text;
                awaitingReply = true;
                userCollapsed = false;
                store.SubmitAskNow(text);
            };
            w.ExpandedChanged += (gen, expanded) =>
            {
                if (gen != windowGen || !active) return;
                userCollapsed = !expanded;
                card.SetExpanded(expanded);
                ArmDone();
                RenderCard();
            };
            w.Dismissed += gen => { if (gen == windowGen && active) HideCard("esc", returnFocus: true); };
            w.SpeakerClicked += gen => { if (gen == windowGen && active) store.Speaker.Stop(SpeechStop.Glyph); };
            return w;
        }

        private void OnCardKey(int gen, CardKeyIntent intent)
        {
            if (gen != windowGen || !active) return;
            switch (intent)
            {
                case CardKeyIntent.Approve: AnswerApproval(Decision.Allow, "enter"); break;
                case CardKeyIntent.Deny: AnswerApproval(Decision.Deny, "esc"); break;
                case CardKeyIntent.StopSpeaking: store.Speaker.Stop(SpeechStop.Esc); break;
                case CardKeyIntent.Stop:
                    if (session is { } ds) _ = store.Client.CancelAsync(ds, CancelScope.Root).ContinueWith(_ => { }, TaskScheduler.Default);
                    card.Stop(Now);
                    RenderCard();
                    break;
                case CardKeyIntent.Dismiss: HideCard("esc", returnFocus: true); break;
                case CardKeyIntent.Open:
                    if ((picked?.Session ?? session) is { } openSession) _ = Links.Open(DeepLink.Session(openSession));
                    break;
                case CardKeyIntent.List:
                    bool open = history.Toggle(store.Ask.Receipts.Entries);
                    picked = null;
                    if (open && !card.Expanded) card.SetExpanded(true);
                    RenderCard();
                    break;
                case CardKeyIntent.CloseList:
                    history.Close();
                    RenderCard();
                    break;
                case CardKeyIntent.PickRow:
                    if (history.Pick() is { } r) { picked = r; RenderCard(); }
                    break;
                case CardKeyIntent.Next:
                case CardKeyIntent.Previous:
                    if (history.Open) { if (history.Move(intent == CardKeyIntent.Next ? 1 : -1)) RenderCard(); }
                    else if (card.Move(intent == CardKeyIntent.Next ? 1 : -1)) { picked = null; RenderCard(); }
                    break;
            }
        }

        private void HideCard(string why, bool returnFocus)
        {
            doneTimer.Stop();
            CloseListen(why);
            active = false;
            approval = null;
            history.Close();
            picked = null;
            if (card.Visible) card.Hide(card.Generation);
            window?.Hide(windowGen, why, returnFocus);
        }

        private void ArmDone()
        {
            if (card.DoneArmed)
            {
                doneTimer.Stop();
                doneTimer.Interval = TimeSpan.FromMilliseconds(AnswerCardState.DoneMs);
                doneTimer.Start();
            }
            else doneTimer.Stop();
        }

        private void OnDoneTimer()
        {
            doneTimer.Stop();
            if (active && card.DoneArmed) HideCard("done timer", returnFocus: false);
        }

        private void RenderCard(ThinkingView? thinking = null, bool? streaming = null)
        {
            if (!active || window is not { } w) return;
            if (w.Generation != windowGen) { active = false; CloseListen("superseded"); return; }
            var reply = store.Receipt as StoreModel.ReceiptRow.Reply;
            w.Present(windowGen, BuildContent(thinking ?? reply?.Thinking, streaming ?? reply?.Streaming ?? false), expanded: card.Expanded);
        }

        private AnswerCardContent BuildContent(ThinkingView? thinking = null, bool streaming = false)
        {
            var x = card.Current;
            bool failed = card.Phase == CardPhase.Failed;
            bool busy = !failed && (streaming || card.Phase == CardPhase.Thinking);
            var approvalBox = approval is { } a ? new CardApprovalBox(a.Question, a.RiskLine, a.Context, a.Line, a.Answered is not null) : null;
            var ctx = new CardKeyContext(approval is { Answered: null }, card.Expanded, busy, card.Speaking, false, history.Open);
            var content = new AnswerCardContent
            {
                Title = "theuth",
                Subtitle = card.Thread.Count > 1 ? $"{card.Index + 1} of {card.Thread.Count}" : card.Phase == CardPhase.Answer && card.Finished && !x.Stopped ? "replied just now" : null,
                ThreadIndex = card.Index,
                ThreadCount = card.Thread.Count,
                Request = x.Request.Length > 0 ? x.Request : null,
                Body = failed ? AnswerCardState.FailedCopy(x.Error) + (x.Answer.Length > 0 ? "\n\n" + x.Answer : "") : x.Answer,
                Streaming = !failed && streaming && x.Answer.Length > 0,
                Collapsed = failed ? AnswerCardState.FailedCopy(x.Error) : card.CollapsedText,
                Status = approval is { Answered: null } ? $"{approval.Question}  {approval.RiskLine}" : card.Copy("Ctrl+Shift+Space", Now),
                Tone = failed ? CardTone.Failed : approval is { Answered: null } ? CardTone.Caution : busy ? CardTone.Working : CardTone.Normal,
                Busy = busy,
                Thinking = thinking,
                Chips = x.Tools,
                Approval = approvalBox,
                Footer = CardKeys.Footer(ctx, !card.Expanded && card.Phase == CardPhase.Answer, "Ctrl+Shift+Space"),
                FollowUp = session is not null && !failed,
                FollowUpHint = "follow up…",
                Speaking = card.Speaking,
                OpenUrl = session is { } ds ? $"theuth://c/{ds}" : null,
            };
            if (history.Open)
            {
                var now = DateTimeOffset.Now;
                content = content with
                {
                    ListRows = history.Rows!.Select(r => new CardListRow(r.Who, AnswerMarkdown.Plain(r.Text.Replace('\n', ' ')), Age(now - r.At))).ToList(),
                    ListSelected = history.Selected,
                };
            }
            else if (picked is { } p)
            {
                content = content with
                {
                    Subtitle = $"{p.Who} · {Age(DateTimeOffset.Now - p.At)} · from the list",
                    Request = null,
                    Body = p.Text,
                    Collapsed = AnswerMarkdown.Plain(new AskReply(p.Session ?? "") { Text = p.Text, Finished = true }.FirstTwoLines),
                    Status = "",
                    Tone = CardTone.Normal,
                    Busy = false,
                    Chips = Array.Empty<ToolChip>(),
                    Approval = null,
                    OpenUrl = (p.Session ?? session) is { } ps ? $"theuth://c/{ps}" : null,
                    Footer = "Ctrl+L list · O open · Esc back",
                };
            }
            return content;
        }

        private static string Age(TimeSpan t) => t.TotalMinutes < 1 ? "now" : t.TotalHours < 1 ? $"{(int)t.TotalMinutes} min" : $"{(int)t.TotalHours} h";
    }

    /// <summary>
    /// Shot hook, no effect unless passed: <c>--pill=idle|listening|typing|done|error|dictation|polishing|point</c> shows the pill in
    /// that state 3 s after start and keeps live controllers out of it. Waveform movement in listening modes uses synthetic PCM/levels.
    /// </summary>
    private static void RunProbe(PillWindow pill, DispatcherQueue dispatcher)
    {
        var mode = Environment.GetCommandLineArgs().FirstOrDefault(a => a.StartsWith("--pill=", StringComparison.Ordinal))?["--pill=".Length..];
        if (mode is null) return;
        pill.Probe = true;
        var start = dispatcher.CreateTimer();
        start.Interval = TimeSpan.FromSeconds(3);
        start.IsRepeating = false;
        start.Tick += (_, _) =>
        {
            start.Stop();
            const string said = "Draft a reply to Anna";
            void StartSyntheticWave()
            {
                var t0 = DateTime.UtcNow;
                var levels = dispatcher.CreateTimer();
                levels.Interval = TimeSpan.FromMilliseconds(33);
                levels.IsRepeating = true;
                var pcm = new float[512];
                levels.Tick += (_, _) =>
                {
                    var t = (DateTime.UtcNow - t0).TotalSeconds;
                    double env = 0.20 + 0.70 * Math.Abs(Math.Sin(t * 3.1)) * Math.Abs(Math.Sin(t * 1.3 + 0.4));
                    for (int i = 0; i < pcm.Length; i++)
                    {
                        double phase = 2.0 * Math.PI * (t + i / 16_000.0);
                        pcm[i] = (float)(env * (0.45 * Math.Sin(phase * 180) + 0.35 * Math.Sin(phase * 620) + 0.20 * Math.Sin(phase * 2100)));
                    }
                    pill.FeedPcm(pcm, AskAudio.SampleRate);
                };
                levels.Start();
            }
            switch (mode)
            {
                case "listening":
                    pill.ShowContent(new PillContent(PillMode.Agent, PillMetrics.Label, said, "about the invoice", PillMetrics.Listening, null, true));
                    StartSyntheticWave();
                    break;
                case "dictation":
                    pill.ShowContent(new PillContent(PillMode.Dictation, "Dictating into Notepad", "Ship the release notes", "before five", PillMetrics.Listening, null, true));
                    StartSyntheticWave();
                    break;
                case "polishing":
                    pill.ShowContent(new PillContent(PillMode.Dictation, "Dictating into Notepad", "Ship the release notes before five", "", PillMetrics.Polishing, null, false));
                    break;
                case "point":
                    pill.ShowContent(new PillContent(PillMode.Point, PillMetrics.PointLabel, "Explain this error", "in the terminal", PillMetrics.Listening, null, true));
                    StartSyntheticWave();
                    break;
                case "typing":
                    pill.ShowContent(new PillContent(PillMode.Agent, PillMetrics.Label, Recording: false), typing: true, typed: "Summarise yesterday's sessions");
                    break;
                case "done":
                    pill.ShowContent(new PillContent(PillMode.Dictation, "Dictating into Notepad", "", "", "✓ 2 lines into Notepad", null, false));
                    break;
                case "error":
                    pill.ShowContent(new PillContent(PillMode.Agent, PillMetrics.Label, Error: "mic lost — the microphone was unplugged", Recording: false));
                    break;
                default:
                    pill.ShowContent(new PillContent(PillMode.Agent, PillMetrics.Label, Recording: false));
                    break;
            }
            Log.Write($"pill probe: --pill={mode} shown (synthetic state, not the microphone)");
        };
        start.Start();
    }
}
