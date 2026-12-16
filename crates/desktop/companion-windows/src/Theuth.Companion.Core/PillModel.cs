namespace Theuth.Companion.Core;

/// <summary>Which key owns the pill (Mac <c>PillMode</c>): dictation, the agent, or point.</summary>
public enum PillMode { Dictation, Agent, Point }

/// <summary>hidden · passive (a HUD that never takes the keyboard) · typing (the input field is up and the window may take focus).</summary>
public enum PillView { Hidden, Passive, Typing }

/// <summary>Everything the pill renders (Mac <c>PillContent</c>); the caller owns it, the pill only draws it.</summary>
public sealed record PillContent(PillMode Mode, string Label, string Finals = "", string Partial = "", string? Status = null, string? Error = null, bool Recording = true);

/// <summary>What the Ask bar's model says right now (<c>AskBarModel</c>), as the pill needs it.</summary>
public sealed record PillSnapshot(bool IsOpen, bool Live, AskVoiceMachine.StateKind Voice, bool Recording, string Text, string Partial, string? Status);

/// <summary>Phase of a Dictation (<c>AnyAppController</c>) gesture for <see cref="PillPresenter.Decide(DictationPillSnapshot)"/>.</summary>
public enum DictationPillPhase { Hidden, Listening, Paused, Polishing, Finishing, Done, Error }

/// <summary>What <c>AnyAppController</c> says right now, as the unified pill needs it.</summary>
public sealed record DictationPillSnapshot(
    DictationPillPhase Phase,
    string Label,
    string Finals = "",
    string Partial = "",
    string? Status = null,
    string? Error = null,
    bool Locked = false);

/// <summary>Phase of a Point/Command (<c>PointController</c>) gesture for <see cref="PillPresenter.Decide(PointPillSnapshot)"/>.</summary>
public enum PointPillPhase { Hidden, Listening, Sending, Done, Error }

/// <summary>What <c>PointController</c> says right now, as the unified pill needs it.</summary>
public sealed record PointPillSnapshot(
    PointPillPhase Phase,
    string Label,
    string Finals = "",
    string Partial = "",
    string? Status = null,
    string? Error = null,
    bool Locked = false);

public sealed record PillPresentation(PillView View, PillContent Content);

public static class PillMetrics
{
    public const int CapsuleWidth = 180, CapsuleHeight = 28;
    /// <summary>The Mac panel's minimum size: the capsule plus 24 pt of padding on every side.</summary>
    public const int MinWidth = 228, MinHeight = 76;
    public const int BottomMargin = 60, Padding = 24, SideMargin = 8;
    public const int TypingWidth = 280, MaxTranscriptWidth = 300;
    public const string Sending = "sending\u2026";
    public const string Polishing = "polishing\u2026";
    public const string Finishing = "finishing\u2026";
    public const string Listening = "listening\u2026";
    public const string Label = "theuth";
    public const string PointLabel = "Point & ask";
    public const string DefaultPlaceholder = "Ask theuth\u2026";
    /// <summary>How long "sending…" stays after Return before the pill goes (the Ask bar's 3 s hold plus a beat).</summary>
    public static readonly TimeSpan SendingStays = TimeSpan.FromSeconds(4);
    public static readonly TimeSpan DoneDismiss = TimeSpan.FromMilliseconds(1200), ErrorDismiss = TimeSpan.FromSeconds(3);
}

public static class PillText
{
    /// <summary>Separator between committed <paramref name="finals"/> and open <paramref name="partial"/> (for two-tone rendering).</summary>
    public static string Separator(string finals, string partial)
    {
        if (finals.Length == 0 || partial.Length == 0) return "";
        return char.IsWhiteSpace(finals[^1]) || char.IsWhiteSpace(partial[0]) ? "" : " ";
    }

    /// <summary>The Mac transcript bubble: finals then the open partial, one space between unless either side already has whitespace.</summary>
    public static string Join(string finals, string partial) => finals + Separator(finals, partial) + partial;

    private static readonly string[] ErrorWords = { "lost", "fail", "couldn", "could not", "blocked", "denied", "no microphone", "refused", "error", "unavailable" };

    /// <summary>A status the model uses for a fault (a mic that failed, was lost or is blocked) rather than progress or an info hint.</summary>
    public static bool IsError(string? status)
    {
        if (string.IsNullOrWhiteSpace(status)) return false;
        foreach (var w in ErrorWords) if (status.Contains(w, StringComparison.OrdinalIgnoreCase)) return true;
        return false;
    }
}

public static class PillPresenter
{
    /// <summary>
    /// Agent mode (<c>AskBarModel</c>): closed Ask bar → hidden; voice press, live dictation or stopping → passive HUD with transcript
    /// and recording waveform; open and idle → typed-input view; fault status → warning row.
    /// </summary>
    public static PillPresentation Decide(PillSnapshot s)
    {
        if (!s.IsOpen) return new PillPresentation(PillView.Hidden, new PillContent(PillMode.Agent, PillMetrics.Label, Recording: false));
        var voiceBusy = s.Voice != AskVoiceMachine.StateKind.Idle || s.Live;
        var error = PillText.IsError(s.Status) ? s.Status : null;
        var content = new PillContent(PillMode.Agent, PillMetrics.Label, s.Text, s.Partial, error is null ? s.Status : null, error,
            Recording: s.Recording && s.Voice == AskVoiceMachine.StateKind.Recording);
        return new PillPresentation(voiceBusy ? PillView.Passive : PillView.Typing, content with { Recording = voiceBusy && content.Recording });
    }

    /// <summary>
    /// Dictation mode (<c>AnyAppController</c>): listening (recording waveform + two-tone transcript), paused, <c>polishing…</c>,
    /// <c>finishing…</c>, done, or error/refusal warning row. Always passive (never steals focus from the target app).
    /// </summary>
    public static PillPresentation Decide(DictationPillSnapshot s)
    {
        var label = string.IsNullOrWhiteSpace(s.Label) ? "Dictating" : s.Label;
        return s.Phase switch
        {
            DictationPillPhase.Hidden => new PillPresentation(PillView.Hidden, new PillContent(PillMode.Dictation, label, Recording: false)),
            DictationPillPhase.Listening => new PillPresentation(PillView.Passive, new PillContent(
                PillMode.Dictation, label, s.Finals, s.Partial,
                string.IsNullOrWhiteSpace(s.Status) ? PillMetrics.Listening : s.Status,
                Error: null, Recording: true)),
            DictationPillPhase.Paused => new PillPresentation(PillView.Passive, new PillContent(
                PillMode.Dictation, label, s.Finals, s.Partial,
                string.IsNullOrWhiteSpace(s.Status) ? "paused" : s.Status,
                Error: null, Recording: false)),
            DictationPillPhase.Polishing => new PillPresentation(PillView.Passive, new PillContent(
                PillMode.Dictation, label, s.Finals, s.Partial,
                string.IsNullOrWhiteSpace(s.Status) ? PillMetrics.Polishing : s.Status,
                Error: null, Recording: false)),
            DictationPillPhase.Finishing => new PillPresentation(PillView.Passive, new PillContent(
                PillMode.Dictation, label, s.Finals, s.Partial,
                string.IsNullOrWhiteSpace(s.Status) ? PillMetrics.Finishing : s.Status,
                Error: null, Recording: false)),
            DictationPillPhase.Done => new PillPresentation(PillView.Passive, new PillContent(
                PillMode.Dictation, label, "", "",
                string.IsNullOrWhiteSpace(s.Status) ? "done" : s.Status,
                Error: null, Recording: false)),
            DictationPillPhase.Error => new PillPresentation(PillView.Passive, new PillContent(
                PillMode.Dictation, label, "", "",
                Status: null,
                Error: !string.IsNullOrWhiteSpace(s.Error) ? s.Error : s.Status ?? "dictation failed",
                Recording: false)),
            _ => new PillPresentation(PillView.Hidden, new PillContent(PillMode.Dictation, label, Recording: false)),
        };
    }

    /// <summary>
    /// Point / Command mode (<c>PointController</c>): listening (recording waveform + two-tone transcript), <c>sending…</c>,
    /// done/hint, or error/refusal warning row. Always passive.
    /// </summary>
    public static PillPresentation Decide(PointPillSnapshot s)
    {
        var label = string.IsNullOrWhiteSpace(s.Label) ? PillMetrics.PointLabel : s.Label;
        return s.Phase switch
        {
            PointPillPhase.Hidden => new PillPresentation(PillView.Hidden, new PillContent(PillMode.Point, label, Recording: false)),
            PointPillPhase.Listening => new PillPresentation(PillView.Passive, new PillContent(
                PillMode.Point, label, s.Finals, s.Partial,
                string.IsNullOrWhiteSpace(s.Status) ? PillMetrics.Listening : s.Status,
                Error: null, Recording: true)),
            PointPillPhase.Sending => new PillPresentation(PillView.Passive, new PillContent(
                PillMode.Point, label, s.Finals, s.Partial,
                string.IsNullOrWhiteSpace(s.Status) ? PillMetrics.Sending : s.Status,
                Error: null, Recording: false)),
            PointPillPhase.Done => new PillPresentation(PillView.Passive, new PillContent(
                PillMode.Point, label, "", "",
                s.Status,
                Error: null, Recording: false)),
            PointPillPhase.Error => new PillPresentation(PillView.Passive, new PillContent(
                PillMode.Point, label, "", "",
                Status: null,
                Error: !string.IsNullOrWhiteSpace(s.Error) ? s.Error : s.Status ?? "point failed",
                Recording: false)),
            _ => new PillPresentation(PillView.Hidden, new PillContent(PillMode.Point, label, Recording: false)),
        };
    }
}

public readonly record struct PillFrame(int X, int Y, int Width, int Height);

public readonly record struct PillWorkArea(int Left, int Top, int Right, int Bottom);

public static class PillPlacement
{
    /// <summary>
    /// The Mac <c>centeredFrame</c> in y-down pixels: horizontally centred on the work area and clamped 8 pt from its sides; the capsule sits 60 pt above the
    /// work-area bottom, and the Mac's 24 pt panel padding below it is part of the offset (the Windows window has no transparent padding), so the window bottom
    /// is at <c>work.Bottom - (60 + 24) * scale</c>. The window grows upward. <paramref name="scale"/> = dpi / 96.
    /// </summary>
    public static PillFrame Frame(int contentWidth, int contentHeight, PillWorkArea work, double scale)
    {
        int Px(double v) => (int)Math.Round(v * scale);
        var w = Math.Max(contentWidth, Px(PillMetrics.CapsuleWidth));
        var h = Math.Max(contentHeight, Px(PillMetrics.CapsuleHeight));
        var mid = (work.Left + work.Right) / 2;
        var side = Px(PillMetrics.SideMargin);
        var x = Math.Min(Math.Max(work.Left + side, mid - w / 2), work.Right - w - side);
        var y = work.Bottom - Px(PillMetrics.BottomMargin + PillMetrics.Padding) - h;
        return new PillFrame(x, y, w, h);
    }
}

/// <summary>
/// The Mac <c>PillController</c>'s state, pure: show / update / typing / dismiss with a generation so a later show cancels a pending dismiss.
/// Return submits (trimmed, empty ignored; the pill stays and says "sending…"), Esc cancels typing and dismisses.
/// </summary>
public sealed class PillStateMachine
{
    public PillView View { get; private set; } = PillView.Hidden;
    public PillContent Content { get; private set; } = new(PillMode.Agent, PillMetrics.Label, Recording: false);
    public string TypingText { get; private set; } = "";
    public string Placeholder { get; private set; } = PillMetrics.DefaultPlaceholder;
    public int Generation { get; private set; }
    public DateTimeOffset? DismissAt { get; private set; }

    public void Show(PillContent content)
    {
        Generation++;
        DismissAt = null;
        EndTyping();
        View = PillView.Passive;
        Content = content;
    }

    /// <summary>Replace the rendered content; false when hidden or unchanged (the Mac ignores an equal one).</summary>
    public bool Update(PillContent content)
    {
        if (View == PillView.Hidden || content == Content) return false;
        Content = content;
        return true;
    }

    public void BeginTyping(string placeholder, string initial = "")
    {
        Generation++;
        DismissAt = null;
        Content = View == PillView.Hidden ? new PillContent(PillMode.Agent, PillMetrics.Label, Recording: false) : Content with { Recording = false, Error = null };
        Placeholder = string.IsNullOrEmpty(placeholder) ? PillMetrics.DefaultPlaceholder : placeholder;
        TypingText = initial;
        View = PillView.Typing;
    }

    public void TypingEdited(string text)
    {
        if (View == PillView.Typing) TypingText = text;
    }

    /// <summary>Return: the trimmed text to send, or null (not typing, or empty). The pill stays up, passive, saying "sending…".</summary>
    public string? CommitTyping()
    {
        if (View != PillView.Typing) return null;
        var trimmed = TypingText.Trim();
        if (trimmed.Length == 0) return null;
        EndTyping();
        View = PillView.Passive;
        Content = Content with { Status = PillMetrics.Sending, Recording = false };
        return trimmed;
    }

    /// <summary>Esc while typing: the pill dismisses at once; false when not typing.</summary>
    public bool CancelTyping()
    {
        if (View != PillView.Typing) return false;
        Hide();
        return true;
    }

    public bool HandleEscape() => CancelTyping();

    /// <summary>Esc while passive (voice hold / error / hint): dismisses immediately; false when hidden or typing.</summary>
    public bool CancelPassive()
    {
        if (View != PillView.Passive) return false;
        Hide();
        return true;
    }

    public bool Hide()
    {
        DismissAt = null;
        EndTyping();
        if (View == PillView.Hidden) return false;
        View = PillView.Hidden;
        return true;
    }

    /// <summary>Dismiss now, or after <paramref name="after"/>; a later <see cref="Show"/> or <see cref="BeginTyping"/> cancels a pending one.</summary>
    public void Dismiss(TimeSpan after, DateTimeOffset now)
    {
        if (after <= TimeSpan.Zero) Hide();
        else DismissAt = now + after;
    }

    /// <summary>The timer: true when a pending dismiss fired and the pill is now hidden.</summary>
    public bool Tick(DateTimeOffset now)
    {
        if (DismissAt is not { } at || now < at) return false;
        DismissAt = null;
        return Hide();
    }

    /// <summary>Follow the Ask bar model: true when the view or the content changed.</summary>
    public bool Apply(PillPresentation p)
    {
        var before = (View, Content, Placeholder);
        switch (p.View)
        {
            case PillView.Hidden:
                if (View != PillView.Hidden && DismissAt is null) Hide();
                break;
            case PillView.Passive:
                if (View == PillView.Hidden || View == PillView.Typing) Show(p.Content);
                else Update(p.Content);
                break;
            default:
                if (View != PillView.Typing) BeginTyping(PillMetrics.DefaultPlaceholder, p.Content.Finals);
                else Update(p.Content with { Finals = Content.Finals });
                break;
        }
        return before != (View, Content, Placeholder);
    }

    private void EndTyping() => TypingText = "";
}

/// <summary>a2b8 review fix 1: which rail window's foreground bookkeeping is live. The capsule when it exists (the pills and the strip are suspended then).</summary>
public static class RailForegroundPick
{
    public static T Choose<T>(bool capsuleLive, bool stripSuspended, T capsule, T pills, T strip) => capsuleLive ? capsule : stripSuspended ? pills : strip;
}