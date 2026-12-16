using System.Globalization;

namespace Theuth.Companion.Core;

// Design 149 §5.1 / D11: the port of UI/store/meeting.ts:156-220 (the current meeting as the island sees it) with the brief
// stack rule :181-190 verbatim. Pure: side effects (meeting_cursor, window show/hide) are the island window's. The inputs
// are Core records (MeetingChange) so the reducer and its tests stand without the Rpc DTOs; Theuth.Companion's
// MeetingWire maps WW1's MeetingEvent / Topic / Brief / Utterance onto them one to one.

/// <summary>A topic button (<c>meeting::Topic</c>).</summary>
public sealed record MeetingTopic(string Id, string Label, long AtMs, string? Brief = null, string? Cached = null, string? Source = null);

/// <summary>A brief in the stack (<c>meeting::Brief</c>); <see cref="Source"/> is the <c>BriefSource</c> word: Auto · Tap · Request · Deeper · Typed · Cache · Oracle.</summary>
public sealed record MeetingBrief(string Id, string? Topic, string Title, IReadOnlyList<string> Bullets, string Source, long AtMs, string? Parent = null, string? Cached = null)
{
    /// <summary>53 §4.6 / 05 §7: an Auto (or Cache) brief queues behind a stepped-back cursor; anything the user asked for jumps.</summary>
    public bool IsAuto => Source is "Auto" or "Cache";
}

/// <summary>One live transcript row (<c>meeting.ts</c> <c>Line</c>); <see cref="Open"/> = rolling partial, replaced by the track's next utterance.</summary>
public sealed record MeetingLine(string Track, long T0Ms, string Text, bool Request, bool Open, string? Speaker)
{
    /// <summary><c>me:</c> / <c>Speaker N:</c> / <c>them:</c> (07 §4).</summary>
    public string Who
    {
        get
        {
            if (Track == "Mic") return "me:";
            if (Speaker is { } s && s.Length > 1 && s[0] == 's' && int.TryParse(s.AsSpan(1), out var n)) return $"Speaker {n}:";
            return "them:";
        }
    }
}

/// <summary>57 §3.4: one oracle verdict; <see cref="Disposition"/> is <c>skip</c> · <c>brief</c> · else escalated.</summary>
public sealed record MeetingOracleRow(string BatchId, string Disposition, bool Tier2, bool? Agreed);

/// <summary><c>meeting::ProcessInfo</c>: the app that holds the mic / is tapped.</summary>
public sealed record MeetingProcess(uint Pid, string Name, string? BundleId = null, bool Active = false)
{
    /// <summary>158 §5.2 <c>&lt;App&gt;</c>: on Windows the image basename without <c>.exe</c>.</summary>
    public string Display => Name.EndsWith(".exe", StringComparison.OrdinalIgnoreCase) ? Name[..^4] : Name;
}

/// <summary>
/// <c>calendar::EventRef</c> (158 §15.1), the fields the island shows and sends; <see cref="Attendees"/> are the other people's names
/// (<c>is_me</c> dropped); <see cref="Description"/> feeds <c>StartMeeting.context</c> (§5.4).
/// </summary>
public sealed record MeetingEventRef(string Id, string Title, string Start, string End, IReadOnlyList<string> Attendees, string? Description = null)
{
    public DateTimeOffset? StartAt => Parse(Start);

    /// <summary>158 §5.2 (b): <c>&lt;Title&gt; · &lt;hh:mm&gt;–&lt;hh:mm&gt;</c> in local time; the title alone when the times do not parse.</summary>
    public string Line => Parse(Start) is { } a && Parse(End) is { } b ? $"{Title} · {a.ToLocalTime():HH:mm}–{b.ToLocalTime():HH:mm}" : Title;

    private static DateTimeOffset? Parse(string s) => DateTimeOffset.TryParse(s, CultureInfo.InvariantCulture, DateTimeStyles.RoundtripKind, out var t) ? t : null;
}

/// <summary><c>detect::Detection</c> (158 §4.5): the prompt; <c>event</c> (W2) and <c>project</c> / <c>brief</c> (W3) are optional.</summary>
public sealed record MeetingDetection(MeetingProcess App, string AppId, string Since, IReadOnlyList<MeetingProcess> Also,
    MeetingEventRef? Event = null, string? Project = null, IReadOnlyList<string>? Brief = null);

/// <summary>
/// 158 §5.2 (c) / §9.4: <c>MeetingEvent::Upcoming</c> — the matched event starts within 5 min; shown alone, above the detection prompt,
/// or merged into it when both name the same event (W3M parity: one pane).
/// </summary>
public sealed record MeetingUpcoming(MeetingEventRef Event, string? Project, IReadOnlyList<string> Brief)
{
    /// <summary>§9.4: island (c) clears at <c>start + 5 min</c> (or when a meeting starts).</summary>
    public static readonly TimeSpan ShowAfterStart = TimeSpan.FromMinutes(5);

    /// <summary>The mock's first line: <c>In N min · &lt;Title&gt;</c>; <c>Now · &lt;Title&gt;</c> once the start has passed.</summary>
    public string Headline(DateTimeOffset now)
    {
        if (Event.StartAt is not { } at) return Event.Title;
        int min = (int)Math.Ceiling((at - now).TotalMinutes);
        return min <= 0 ? $"Now · {Event.Title}" : $"In {min} min · {Event.Title}";
    }

    /// <summary>The mock's source line under the bullets; null without a project (§9.4: no project, no brief).</summary>
    public string? SourceLine => Project is not { Length: > 0 } ? null
        : Event.Attendees.Count > 0 ? $"From the last meetings in {Project} · attendees {string.Join(", ", Event.Attendees.Take(4))}"
        : $"From the last meetings in {Project}";

    public bool Expired(DateTimeOffset now) => Event.StartAt is { } at && now > at + ShowAfterStart;
}

/// <summary>158 §5.2 / §15.4 <c>MeetingSlice.prompt</c>: the island state that is not the meeting itself.</summary>
public abstract record MeetingPrompt
{
    private MeetingPrompt() { }

    /// <summary>(a) "&lt;App&gt; is using your microphone" — Start recording · Not now · Never for &lt;App&gt;.</summary>
    public sealed record Detected(MeetingDetection Detection) : MeetingPrompt;

    /// <summary>(d) "&lt;App&gt; stopped using your microphone N s ago — Stop recording?" — Stop · Keep recording.</summary>
    public sealed record Stop(string Meeting, MeetingProcess App, uint ReleasedForS) : MeetingPrompt;
}

/// <summary>173: one capture track's health (<c>Ok</c> · <c>Recovering</c> · <c>Lost</c> · <c>Degraded</c>).</summary>
public sealed record MeetingCaptureHealth(string State, string? Reason = null, string? Since = null)
{
    public static readonly MeetingCaptureHealth Ok = new("Ok");
    public bool IsOk => State is "" or "Ok";
}

/// <summary>173: both capture tracks' health (<c>Capture</c> event / <c>meeting_status.capture</c>); all <see cref="MeetingCaptureHealth.Ok"/> outside a recording.</summary>
public sealed record MeetingCaptureStatus(MeetingCaptureHealth Mic, MeetingCaptureHealth System)
{
    public static readonly MeetingCaptureStatus Ok = new(MeetingCaptureHealth.Ok, MeetingCaptureHealth.Ok);
    public bool IsOk => Mic.IsOk && System.IsOk;
}

/// <summary>What the reducer consumes: the <c>MeetingEvent</c> variants the island reads plus the meeting session's turn activity.</summary>
public abstract record MeetingChange
{
    private MeetingChange() { }

    public sealed record Started(string Meeting, string Session, string? App = null) : MeetingChange;

    /// <summary><see cref="State"/> is the <c>MeetingState</c> word (<c>Post</c> for the tagged variant, with <see cref="PostStage"/>).</summary>
    public sealed record State(string Meeting, string StateWord, IReadOnlyList<string> Degraded, string? PostStage = null) : MeetingChange;

    /// <summary>173: a capture track's health changed.</summary>
    public sealed record Capture(string Meeting, MeetingCaptureStatus Status) : MeetingChange;

    public sealed record TopicAdded(string Meeting, MeetingTopic Topic) : MeetingChange;

    public sealed record TopicRemoved(string Meeting, string Topic, string Why) : MeetingChange;

    public sealed record Brief(string Meeting, MeetingBrief Value) : MeetingChange;

    public sealed record Utterance(string Meeting, string Track, long T0Ms, string Text, bool Request, bool Final, string? Speaker) : MeetingChange;

    /// <summary><c>Level</c>: the meters (kept on the snapshot for the strip; <c>meeting.ts</c> drives them from a ref).</summary>
    public sealed record Level(string Meeting, float MicRms, float SystemRms) : MeetingChange;

    public sealed record Listening(string Meeting, bool Held) : MeetingChange;

    public sealed record ApprovalWaiting(string Meeting, bool Waiting) : MeetingChange;

    public sealed record PostProgress(string Meeting, string Stage, int Pct) : MeetingChange;

    public sealed record ReviewReady(string Meeting) : MeetingChange;

    public sealed record Deleted(string Meeting) : MeetingChange;

    public sealed record OracleDeciding(string Meeting, string BatchId) : MeetingChange;

    public sealed record OracleDecision(string Meeting, MeetingOracleRow Decision) : MeetingChange;

    /// <summary><c>Summarized</c>: the title is set; the island keeps its slice (decoded for parity with Swift, 158 §18 c6).</summary>
    public sealed record Summarized(string Meeting, string Title) : MeetingChange;

    /// <summary>158 §4.5: an eligible app has held the mic ≥ 15 s. No meeting yet.</summary>
    public sealed record Detected(MeetingDetection Detection) : MeetingChange;

    /// <summary>158 §4.5: the prompt went away; <see cref="Reason"/> is <c>NotNow</c> · <c>Never</c> · <c>Released</c> · <c>Started</c>.</summary>
    public sealed record DetectionCleared(string AppId, string Reason) : MeetingChange;

    /// <summary>158 §4.4 rule 7: the detected app released the mic for <see cref="ReleasedForS"/> — "Stop recording?". Re-sent every 30 s.</summary>
    public sealed record AppReleased(string Meeting, MeetingProcess App, uint ReleasedForS) : MeetingChange;

    /// <summary>158 §9.4 (W3): a matched-or-remembered event starts within 5 min — island state (c). Re-sent by the engine's one-minute tick.</summary>
    public sealed record Upcoming(MeetingEventRef Event, string? Project, IReadOnlyList<string>? Bullets) : MeetingChange;

    /// <summary><c>TurnStarted</c> → "thinking…", <c>ToolCallStarted</c> → "‹name›…", <c>TurnFinished</c> → null; only for the meeting's session.</summary>
    public sealed record Activity(string Session, string? Text) : MeetingChange;
}

/// <summary>The island's view of the meeting (<c>MeetingSlice</c>). Immutable; <see cref="MeetingReducer"/> returns the next one.</summary>
public sealed record MeetingSnapshot
{
    public static readonly MeetingSnapshot Empty = new();

    public string? Meeting { get; init; }

    public string? Session { get; init; }

    /// <summary>The <c>MeetingState</c> word: Idle · Starting · Recording · Paused · Stopping · Post · Review · Summarizing · Done · Failed.</summary>
    public string State { get; init; } = "Idle";

    public IReadOnlyList<string> Degraded { get; init; } = Array.Empty<string>();

    /// <summary>Recording clock at <see cref="ClockAt"/>; ticking while <see cref="State"/> is Recording.</summary>
    public long ElapsedMs { get; init; }

    public DateTimeOffset ClockAt { get; init; }

    public IReadOnlyList<MeetingTopic> Topics { get; init; } = Array.Empty<MeetingTopic>();

    /// <summary>Tapped, brief not arrived yet: greyed.</summary>
    public IReadOnlyList<string> Tapped { get; init; } = Array.Empty<string>();

    /// <summary>Oldest first; <see cref="Cursor"/> indexes it (−1 = empty).</summary>
    public IReadOnlyList<MeetingBrief> Briefs { get; init; } = Array.Empty<MeetingBrief>();

    public int Cursor { get; init; } = -1;

    /// <summary>Auto briefs that arrived while stepped back (decision 11): the <c>↑N new</c> badge.</summary>
    public int Unseen { get; init; }

    public bool Listening { get; init; }

    public bool ApprovalWaiting { get; init; }

    public string? Activity { get; init; }

    /// <summary>Post pipeline (04 §7): the stage and its 0–100 progress; null outside Post.</summary>
    public (string Stage, int Pct)? Progress { get; init; }

    public IReadOnlyList<MeetingOracleRow> Oracle { get; init; } = Array.Empty<MeetingOracleRow>();

    public string? Deciding { get; init; }

    /// <summary>The last <see cref="MeetingReducer.LinesKeep"/> live rows, oldest first; at most one open row per track.</summary>
    public IReadOnlyList<MeetingLine> Lines { get; init; } = Array.Empty<MeetingLine>();

    /// <summary>The last <c>Level</c> (0–1 RMS) per track.</summary>
    public float MicLevel { get; init; }

    public float SystemLevel { get; init; }

    /// <summary>158 §5: the detection or stop prompt; the island shows while one is set (<see cref="IslandModel.ShouldShow"/>).</summary>
    public MeetingPrompt? Prompt { get; init; }

    /// <summary>158 §5.2 (c): the upcoming brief; its own slot beside <see cref="Prompt"/> (both show when both apply, one pane when they share the event).</summary>
    public MeetingUpcoming? Upcoming { get; init; }

    /// <summary>The event id the user dismissed (158 §5.2 c "Dismiss"): the engine re-sends <c>Upcoming</c> each minute, so the reducer ignores that one.</summary>
    public string? UpcomingDismissed { get; init; }

    /// <summary>"Keep recording" answered at this <c>released_for_s</c>: the engine re-sends <c>AppReleased</c> every 30 s with a growing count and those are muted; a smaller/equal count is a fresh episode and asks again.</summary>
    public uint? KeptReleasedForS { get; init; }

    /// <summary>173: both capture tracks' health (<c>Capture</c> events / <c>meeting_status.capture</c>); all <see cref="MeetingCaptureHealth.Ok"/> outside a recording.</summary>
    public MeetingCaptureStatus Capture { get; init; } = MeetingCaptureStatus.Ok;

    /// <summary>The tapped app's display name (<c>Started.process.name</c>); null after a reconnect (<c>meeting_status</c> has none).</summary>
    public string? App { get; init; }

    /// <summary>158 §5.1: the island shows for a prompt or an upcoming brief (<see cref="IslandModel.ShouldShow"/>).</summary>
    public bool Prompting => Prompt is not null || Upcoming is not null;

    /// <summary>W3M parity (3): the detection prompt and the upcoming brief name the same event → ONE pane, the prompt, with the brief merged in.</summary>
    public bool UpcomingMerged => Upcoming is { } u && Prompt is MeetingPrompt.Detected d && d.Detection.Event?.Id == u.Event.Id;

    /// <summary>The detection prompt as rendered: its own non-empty brief / project, else the merged upcoming's (an empty brief never replaces a non-empty one).</summary>
    public MeetingDetection? DetectedShown => Prompt is not MeetingPrompt.Detected d ? null
        : !UpcomingMerged ? d.Detection
        : d.Detection with { Brief = d.Detection.Brief is { Count: > 0 } b ? b : Upcoming!.Brief, Project = d.Detection.Project ?? Upcoming!.Project };

    /// <summary>The brief under the cursor.</summary>
    public MeetingBrief? Current => Cursor >= 0 && Cursor < Briefs.Count ? Briefs[Cursor] : null;

    /// <summary>The recording clock is on while recording (pauses are gaps, 01 §3).</summary>
    public bool IsLive => State is "Recording" or "Paused";

    /// <summary>Recording clock now.</summary>
    public long Elapsed(DateTimeOffset now) => ElapsedMs + (State == "Recording" ? (long)(now - ClockAt).TotalMilliseconds : 0);

    /// <summary>The newest topic or brief time, for D10's 10-minute pending window; null when there is none.</summary>
    public long? LastTopicOrBriefMs
    {
        get
        {
            long? best = null;
            foreach (var t in Topics) best = best is { } b ? Math.Max(b, t.AtMs) : t.AtMs;
            foreach (var b in Briefs) best = best is { } x ? Math.Max(x, b.AtMs) : b.AtMs;
            return best;
        }
    }
}

public static class MeetingReducer
{
    /// <summary>Oracle verdicts kept per meeting (57 §3.4).</summary>
    public const int OracleKeep = 50;

    /// <summary>Live transcript lines kept for the transcript dropdown (03 §2).</summary>
    public const int LinesKeep = 200;

    /// <summary><c>meeting.ts</c> <c>live</c>: Recording or Paused.</summary>
    public static bool Live(string state) => state is "Recording" or "Paused";

    /// <summary>Pure transition (<c>reduce</c>), <paramref name="now"/> standing in for <c>Date.now()</c>.</summary>
    public static MeetingSnapshot Reduce(MeetingSnapshot s, MeetingChange e, DateTimeOffset now)
    {
        switch (e)
        {
            case MeetingChange.Started st:
                return MeetingSnapshot.Empty with { Meeting = st.Meeting, Session = st.Session, App = st.App, State = "Recording", ClockAt = now };
            case MeetingChange.State c:
            {
                if (s.Meeting is not null && s.Meeting != c.Meeting) return s;
                bool live = Live(c.StateWord);
                return s with
                {
                    Meeting = c.Meeting,
                    State = c.StateWord,
                    Degraded = c.Degraded,
                    ElapsedMs = s.Elapsed(now),
                    ClockAt = now,
                    // The cues end with the recording.
                    Listening = live && s.Listening,
                    ApprovalWaiting = live && s.ApprovalWaiting,
                    Activity = live ? s.Activity : null,
                    Capture = live ? s.Capture : MeetingCaptureStatus.Ok,
                    Progress = c.StateWord == "Post" ? s.Progress : null,
                    // 158 §5.2 (d): the stop prompt ends with the recording; a detection prompt is not the meeting's. (c) never shows beside a live meeting.
                    Prompt = s.Prompt is MeetingPrompt.Stop && !live ? null : s.Prompt,
                    KeptReleasedForS = live ? s.KeptReleasedForS : null,
                    Upcoming = live ? null : s.Upcoming,
                };
            }
            case MeetingChange.Capture cap:
                return s.Meeting == cap.Meeting ? s with { Capture = cap.Status } : s;
            case MeetingChange.TopicAdded t:
                return s with { Topics = s.Topics.Where(x => x.Id != t.Topic.Id).Append(t.Topic).ToArray() };
            case MeetingChange.TopicRemoved r:
                return s with { Topics = s.Topics.Where(x => x.Id != r.Topic).ToArray(), Tapped = s.Tapped.Where(x => x != r.Topic).ToArray() };
            case MeetingChange.Brief b:
            {
                var briefs = s.Briefs.Append(b.Value).ToArray();
                int top = briefs.Length - 1;
                // 53 §4.6: Auto at the top → show; Auto stepped back → queue and badge; anything the user asked for jumps.
                // 05 §7: a Cache brief (the actor's alias scan) is an Auto for the stack.
                if (b.Value.IsAuto && s.Briefs.Count > 0 && s.Cursor < s.Briefs.Count - 1)
                    return s with { Briefs = briefs, Unseen = s.Unseen + 1 };
                return s with
                {
                    Briefs = briefs,
                    Cursor = top,
                    Unseen = 0,
                    Tapped = b.Value.Topic is { } tp ? s.Tapped.Where(x => x != tp).ToArray() : s.Tapped,
                };
            }
            case MeetingChange.Listening l:
                return s with { Listening = l.Held };
            case MeetingChange.ApprovalWaiting a:
                return s with { ApprovalWaiting = a.Waiting };
            case MeetingChange.PostProgress p:
                if (s.Meeting is not null && s.Meeting != p.Meeting) return s;
                return s with { Meeting = p.Meeting, State = "Post", Progress = (p.Stage, p.Pct) };
            case MeetingChange.ReviewReady rr:
                return s.Meeting == rr.Meeting ? s with { State = "Review", Progress = null } : s;
            case MeetingChange.Deleted d:
                return s.Meeting == d.Meeting ? MeetingSnapshot.Empty : s;
            case MeetingChange.OracleDeciding od:
                return s.Meeting == od.Meeting ? s with { Deciding = od.BatchId } : s;
            case MeetingChange.OracleDecision dec:
            {
                if (s.Meeting != dec.Meeting) return s;
                int i = IndexOf(s.Oracle, x => x.BatchId == dec.Decision.BatchId);
                var oracle = i >= 0
                    ? s.Oracle.Select((x, j) => j == i ? dec.Decision : x).ToArray()
                    : s.Oracle.Append(dec.Decision).TakeLast(OracleKeep).ToArray();
                return s with { Oracle = oracle, Deciding = s.Deciding == dec.Decision.BatchId ? null : s.Deciding };
            }
            case MeetingChange.Utterance u:
            {
                if (s.Meeting != u.Meeting) return s;
                var line = new MeetingLine(u.Track, u.T0Ms, u.Text, u.Request, Open: !u.Final, u.Speaker);
                // A labelled re-publish of a committed row updates it in place (07 §3).
                int i = u.Final && u.Speaker is not null ? IndexOf(s.Lines, l => !l.Open && l.Track == u.Track && l.T0Ms == line.T0Ms) : -1;
                if (i >= 0) return s with { Lines = s.Lines.Select((l, j) => j == i ? line : l).ToArray() };
                var kept = s.Lines.Where(l => !(l.Open && l.Track == u.Track));
                return s with { Lines = kept.Append(line).TakeLast(LinesKeep).ToArray() };
            }
            case MeetingChange.Level lv:
                return s.Meeting == lv.Meeting ? s with { MicLevel = lv.MicRms, SystemLevel = lv.SystemRms } : s;
            case MeetingChange.Activity act:
                return s.Session == act.Session ? s with { Activity = act.Text } : s;
            // 158 §5: the prompt. `Started` (above) empties the slice, which also clears it (`Cleared::Started` is a no-op then).
            case MeetingChange.Detected d:
                return s with { Prompt = new MeetingPrompt.Detected(d.Detection) };
            case MeetingChange.DetectionCleared dc:
                return s.Prompt is MeetingPrompt.Detected pd && pd.Detection.AppId == dc.AppId ? s with { Prompt = null } : s;
            case MeetingChange.AppReleased ar:
                if (s.Meeting != ar.Meeting || !Live(s.State)) return s;
                if (s.KeptReleasedForS is { } keptForS && ar.ReleasedForS > keptForS) return s; // re-send of the episode the user kept
                return s with { Prompt = new MeetingPrompt.Stop(ar.Meeting, ar.App, ar.ReleasedForS), KeptReleasedForS = null };
            case MeetingChange.Upcoming up:
            {
                // W3M parity (2): not beside a live meeting; (1) a dismissed event stays dismissed; a re-send with an empty brief keeps the bullets it had.
                if (Live(s.State) || up.Event.Id == s.UpcomingDismissed) return s;
                var bullets = up.Bullets is { Count: > 0 } b ? b : s.Upcoming is { } old && old.Event.Id == up.Event.Id ? old.Brief : Array.Empty<string>();
                return s with { Upcoming = new MeetingUpcoming(up.Event, up.Project, bullets) };
            }
            default:
                return s;
        }
    }

    /// <summary>158 §5.2 (d) "Keep recording": clears the stop prompt and mutes the engine's 30 s re-sends of this release episode (<see cref="MeetingSnapshot.KeptReleasedForS"/>).</summary>
    public static MeetingSnapshot KeepRecording(MeetingSnapshot s) =>
        s.Prompt is MeetingPrompt.Stop st ? s with { Prompt = null, KeptReleasedForS = st.ReleasedForS } : s;

    /// <summary>158 §5.2 (c) Dismiss: the upcoming brief goes and its event is not shown again (the engine keeps re-sending it until <c>start + 5 min</c>).</summary>
    public static MeetingSnapshot DismissUpcoming(MeetingSnapshot s) =>
        s.Upcoming is { } u ? s with { Upcoming = null, UpcomingDismissed = u.Event.Id } : s;

    /// <summary>§9.4: island (c) clears at <c>start + 5 min</c>; the controller's tick calls this.</summary>
    public static MeetingSnapshot Expire(MeetingSnapshot s, DateTimeOffset now) =>
        s.Upcoming is { } u && u.Expired(now) ? s with { Upcoming = null } : s;

    /// <summary>Step the cursor (+1 newer, −1 older); stepping up eats the badge one by one, down leaves it.</summary>
    public static MeetingSnapshot Move(MeetingSnapshot s, int delta)
    {
        int cursor = Math.Min(s.Briefs.Count - 1, Math.Max(0, s.Cursor + delta));
        if (cursor == s.Cursor) return s;
        return s with { Cursor = cursor, Unseen = Math.Min(s.Unseen, s.Briefs.Count - 1 - cursor) };
    }

    /// <summary>
    /// Island fix §N: show the brief at <paramref name="index"/> (clamped). The ONE path behind a topic pill whose brief exists,
    /// the older/newer buttons and J/K/↑/↓.
    /// </summary>
    public static MeetingSnapshot ShowAt(MeetingSnapshot s, int index)
    {
        if (s.Briefs.Count == 0) return s;
        int cursor = Math.Min(s.Briefs.Count - 1, Math.Max(0, index));
        if (cursor == s.Cursor) return s;
        return s with { Cursor = cursor, Unseen = Math.Min(s.Unseen, s.Briefs.Count - 1 - cursor) };
    }

    /// <summary>J/↓ = next down the stack (−1, older); K/↑ = previous up the stack (+1, newer), matching macOS <c>IslandPanel.swift:323</c>.</summary>
    public const int NextBriefDelta = -1;

    /// <summary>K/↑ = previous up the stack (+1, newer).</summary>
    public const int PreviousBriefDelta = +1;

    /// <summary>J/↓ (−1, older) and K/↑ (+1, newer): the brief index <paramref name="delta"/> away from the cursor, wrapping at both ends; −1 when there are none.</summary>
    public static int CycleIndex(MeetingSnapshot s, int delta)
    {
        int n = s.Briefs.Count;
        if (n == 0) return -1;
        int from = s.Cursor < 0 ? (delta > 0 ? -1 : 0) : s.Cursor;
        return ((from + delta) % n + n) % n;
    }

    /// <summary>The focused topic index after a cursor move (follows <see cref="MeetingBrief.Topic"/> when present, else clamps).</summary>
    public static int FocusedTopicAfterBriefMove(MeetingSnapshot s, int currentFocused)
    {
        if (s.Topics.Count == 0) return 0;
        if (s.Current?.Topic is { } topicId)
        {
            int idx = IndexOf(s.Topics, t => t.Id == topicId);
            if (idx >= 0) return idx;
        }
        return Math.Clamp(currentFocused, 0, s.Topics.Count - 1);
    }

    /// <summary>The topic id <c>E</c> dismisses for <paramref name="focusedIndex"/> (clamped into <see cref="MeetingSnapshot.Topics"/>), or null when empty.</summary>
    public static string? FocusedTopicId(MeetingSnapshot s, int focusedIndex) =>
        s.Topics.Count == 0 ? null : s.Topics[Math.Clamp(focusedIndex, 0, s.Topics.Count - 1)].Id;

    /// <summary>158 §5.4: <c>title</c> and <c>context</c> (description capped at 1 000 chars) passed to <c>meeting_start</c> from a detected prompt.</summary>
    public static (string? Title, string? Context) DetectedStartMetadata(MeetingDetection d)
    {
        if (d.Event is not { } ev) return (null, null);
        string? ctx = ev.Description is { Length: > 0 } desc
            ? (desc.Length > 1000 ? desc[..1000] : desc)
            : null;
        return (ev.Title, ctx);
    }

    /// <summary>The newest brief of <paramref name="topic"/> (its own <c>brief</c> id first, else the latest brief naming it), or −1: a pill click walks to it.</summary>
    public static int TopicBriefIndex(MeetingSnapshot s, string topic)
    {
        var t = s.Topics.FirstOrDefault(x => x.Id == topic);
        if (t?.Brief is { } id)
        {
            int at = IndexOf(s.Briefs, b => b.Id == id);
            if (at >= 0) return at;
        }
        for (int i = s.Briefs.Count - 1; i >= 0; i--) if (s.Briefs[i].Topic == topic) return i;
        return -1;
    }

    public static MeetingSnapshot MarkTapped(MeetingSnapshot s, string topic) =>
        s.Tapped.Contains(topic) ? s : s with { Tapped = s.Tapped.Append(topic).ToArray() };

    /// <summary><c>meeting_status</c> + <c>meeting_briefs</c> + <c>meeting_live</c> → the snapshot (connect, reconnect).</summary>
    public static MeetingSnapshot Hydrate(
        string? meeting, string? session, string state, IReadOnlyList<string> degraded, long elapsedMs, string? cursor,
        IReadOnlyList<MeetingTopic> topics, bool approvalWaiting, IReadOnlyList<MeetingBrief> briefs, IReadOnlyList<MeetingLine> lines, DateTimeOffset now,
        MeetingDetection? detection = null, MeetingCaptureStatus? capture = null)
    {
        int at = cursor is null ? -1 : IndexOf(briefs, b => b.Id == cursor);
        return MeetingSnapshot.Empty with
        {
            Meeting = meeting,
            Session = session,
            State = state,
            Degraded = degraded,
            ElapsedMs = elapsedMs,
            ClockAt = now,
            Topics = topics,
            Briefs = briefs,
            Cursor = at >= 0 ? at : briefs.Count - 1,
            ApprovalWaiting = approvalWaiting,
            Lines = lines.TakeLast(LinesKeep).ToArray(),
            Prompt = detection is null ? null : new MeetingPrompt.Detected(detection),
            Capture = capture ?? MeetingCaptureStatus.Ok,
        };
    }

    // MARK: 173 capture health warnings & strip badges (macOS MeetingReducer.swift:289-375)

    /// <summary>Local <c>HH:mm</c> of an RFC 3339 stamp; the stamp itself when it does not parse.</summary>
    public static string HhMm(string rfc3339) =>
        DateTimeOffset.TryParse(rfc3339, CultureInfo.InvariantCulture, DateTimeStyles.RoundtripKind, out var d)
            ? d.ToLocalTime().ToString("HH:mm", CultureInfo.InvariantCulture)
            : rfc3339;

    private static string? TrackWarning(MeetingCaptureHealth h, string source, string device, string permission) => h.State switch
    {
        "Recovering" => $"Not hearing {source} since {HhMm(h.Since ?? "")} — reconnecting…",
        "Lost" when h.Reason == "PermissionDenied" =>
            $"Not hearing {source} since {HhMm(h.Since ?? "")} — {permission} permission is off (Settings → Privacy & security). Retrying…",
        "Lost" =>
            $"Not hearing {source} since {HhMm(h.Since ?? "")}. Still silent — check the {device} device or {permission} permission. Retrying…",
        "Degraded" => $"{source}'s audio tap failed; recording all system audio instead",
        _ => null,
    };

    /// <summary>173: what the user should read about capture health — system track first, then mic; null when both are heard.</summary>
    public static string? CaptureWarning(MeetingCaptureStatus capture, string? app)
    {
        var sys = TrackWarning(capture.System, app ?? "the meeting app", "output", "System Audio Recording");
        var mic = TrackWarning(capture.Mic, "your microphone", "input", "Microphone");
        if (sys is not null && mic is not null) return $"{sys} · {mic}";
        return sys ?? mic;
    }

    /// <summary>173: the strip's badge word for capture health, system track first; null when both are heard.</summary>
    public static string? CaptureBadge(MeetingCaptureStatus c)
    {
        string? sys = c.System.State switch
        {
            "Lost" when c.System.Reason == "PermissionDenied" => "no system audio permission",
            "Lost" => "system audio lost",
            "Recovering" => "reconnecting audio",
            "Degraded" => "system audio fallback",
            _ => null,
        };
        if (sys is not null) return sys;
        return c.Mic.State switch
        {
            "Lost" when c.Mic.Reason == "PermissionDenied" => "no mic permission",
            "Lost" => "mic lost",
            "Recovering" => "reconnecting mic",
            _ => null,
        };
    }

    /// <summary>173: the collapsed pill's warning while a track is not heard, system track first; null when both are heard.</summary>
    public static string? CapturePill(MeetingCaptureStatus c, string? app)
    {
        string? sys = c.System.State switch
        {
            "Recovering" or "Lost" => $"Not hearing {app ?? "the meeting app"}",
            "Degraded" => "Recording all system audio",
            _ => null,
        };
        if (sys is not null) return sys;
        return c.Mic.State switch
        {
            "Recovering" or "Lost" or "Degraded" => "Not hearing your microphone",
            _ => null,
        };
    }

    /// <summary>One degradation's strip word; denied permissions return null (live capture badge carries them), ended fallbacks return null.</summary>
    public static string? Badge(string degradation)
    {
        if (degradation.StartsWith("SttDown", StringComparison.Ordinal)) return "transcription down";
        if (degradation.StartsWith("PermissionDenied", StringComparison.Ordinal)) return null;
        if (degradation.StartsWith("SystemAudioFallback", StringComparison.Ordinal))
        {
            if (degradation.Contains("ended", StringComparison.Ordinal)) return null;
            // Raw JSON from Rpc.Degradation.Detail: ended when until_ms is a non-null number.
            int idx = degradation.IndexOf("\"until_ms\":", StringComparison.Ordinal);
            if (idx >= 0)
            {
                var rest = degradation.AsSpan(idx + "\"until_ms\":".Length).TrimStart();
                if (!rest.StartsWith("null", StringComparison.Ordinal)) return null;
            }
            return "system audio fallback";
        }
        return degradation switch
        {
            "MicNoAec" => "headphones recommended",
            "ModelDown" => "model down",
            "DiskLow" => "disk low",
            "NearMaxLength" => "10 min left",
            "NoNote" => "no note",
            "DiarizationDown" => "speaker labels down",
            _ => null,
        };
    }

    /// <summary>The live strip's badges: degradations (deduped against the capture badge), capture badge, then approval/listening cues.</summary>
    public static IReadOnlyList<string> StripBadges(MeetingSnapshot s)
    {
        var alert = CaptureBadge(s.Capture);
        var list = new List<string>();
        foreach (var d in s.Degraded)
        {
            if (Badge(d) is { } word && word != alert && !list.Contains(word)) list.Add(word);
        }
        if (alert is not null) list.Add(alert);
        if (s.ApprovalWaiting) list.Add("approval waiting");
        if (s.Listening) list.Add("listening…");
        return list;
    }

    /// <summary>57 §3.4 counters as one line: <c>14 skipped · 3 briefs · 2 escalated · 5 tier 2 calls · agreed 92 %</c>; null when nothing ran.</summary>
    public static string? OracleSummary(IReadOnlyList<MeetingOracleRow> oracle)
    {
        if (oracle.Count == 0) return null;
        int skipped = 0, briefs = 0, escalated = 0, tier2 = 0, judged = 0, agreed = 0;
        foreach (var d in oracle)
        {
            if (d.Disposition == "skip") skipped++;
            else if (d.Disposition == "brief") briefs++;
            else escalated++;
            if (d.Tier2) tier2++;
            if (d.Agreed is { } a)
            {
                judged++;
                if (a) agreed++;
            }
        }
        var parts = new List<string>
        {
            $"{skipped} skipped", $"{briefs} brief{(briefs == 1 ? "" : "s")}", $"{escalated} escalated", $"{tier2} tier 2 call{(tier2 == 1 ? "" : "s")}",
        };
        if (judged > 0) parts.Add($"agreed {(int)Math.Round(100.0 * agreed / judged)} %");
        return string.Join(" · ", parts);
    }

    private static int IndexOf<T>(IReadOnlyList<T> xs, Func<T, bool> pred)
    {
        for (int i = 0; i < xs.Count; i++) if (pred(xs[i])) return i;
        return -1;
    }
}
