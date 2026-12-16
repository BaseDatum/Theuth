using System.Globalization;
using System.Text;
using System.Text.RegularExpressions;
using Theuth.Companion.Rpc;

namespace Theuth.Companion.Core;

/// <summary>Kind of structured card produced by <see cref="TranscriptFilter"/> for non-bubble transcript rows.</summary>
public enum TranscriptCardKind
{
    Peer,
    Subagent,
    Job,
    JobIdle,
    Schedule,
    Reminder,
    Desk,
    Wake,
    Anomaly,
    Advisory,
    EngineNotice,
    Resume,
    ChildLost,
    ChildState,
    Autoresearch,
    CellResult,
    Moved,
    EngineRestart,
    ContactInbox,
    ContactMessage,
    File,
    Vision,
    ParentView,
    Meeting,
    Broadcast,
    AppInput,
    BoardAsk,
    SharedMessage,
}

public enum TranscriptChipKind
{
    Skill,
    Attachment,
    Screen,
    Image,
    Document,
    Channel,
}

/// <summary>Compact metadata chip attached to a user message row (skills, attachments, screen context, channel origin, etc.).</summary>
public sealed record TranscriptChip(TranscriptChipKind Kind, string Label, string? Detail = null);

/// <summary>
/// One display-ready transcript row for the companion's chat panel.
/// Ported from macOS <c>CompanionCore/TranscriptFilter.swift</c>, mirroring the desktop UI's <c>injected.ts</c>,
/// <c>time.ts</c>, <c>reduce.ts</c>, <c>Message.tsx</c>, and <c>MessageUser.tsx</c>.
/// </summary>
public abstract record TranscriptRow
{
    private TranscriptRow() { }

    public sealed record User(string Text, ValueList<TranscriptChip> Chips, string? Caption = null) : TranscriptRow;
    public sealed record Assistant(string Text) : TranscriptRow;
    public sealed record Tool(string Name, string Summary, bool? IsError = null) : TranscriptRow;
    public sealed record Card(TranscriptCardKind Kind, string Title, string? Subtitle = null, string? Body = null) : TranscriptRow;
    public sealed record Info(string Title, string? Detail = null) : TranscriptRow;
    public sealed record Error(string Text) : TranscriptRow;
}

/// <summary>Pure transcript classifier and visibility filter ported from Mac <c>TranscriptFilter.swift</c>.</summary>
public static class TranscriptFilter
{
    public static readonly IReadOnlyDictionary<string, string> EngineNotices = new Dictionary<string, string>(StringComparer.Ordinal)
    {
        ["todo_continue"] = "Nudge",
        ["rounds"] = "Tool rounds",
        ["context_pressure"] = "Context pressure",
        ["recovery"] = "Recovery",
        ["continue"] = "Continuation",
        ["steer"] = "Tool correction",
        ["surface_error"] = "Display correction",
        ["todo"] = "Todo reminder",
        ["knowledge"] = "Knowledge reminder",
        ["vision"] = "Images unseen",
        ["nudge"] = "Nudge",
        ["journal"] = "Journal",
        ["budget"] = "Budget spent",
    };

    public static readonly IReadOnlySet<string> HiddenTags = new HashSet<string>(StringComparer.Ordinal)
    {
        "context_summary",
        "runtime",
        "surface_error",
        "notebook",
        "cell_error",
        "notebook_changes",
        "whiteboard",
        "whiteboard_changes",
        "task_graph",
    };

    public static readonly IReadOnlyDictionary<string, string> HarnessNotes = new Dictionary<string, string>(StringComparer.Ordinal)
    {
        ["ledger"] = "Ledger updated",
        ["recall"] = "Recalled from earlier",
        ["log_hits"] = "Recalled from log",
        ["tools"] = "Tools changed",
    };

    public static readonly IReadOnlySet<string> SelfClosingTags = new HashSet<string>(StringComparer.Ordinal)
    {
        "session_moved",
        "engine_restart",
        "contact_inbox",
        "message_file",
    };

    public static readonly IReadOnlySet<string> SpecialClassifiedTags = new HashSet<string>(StringComparer.Ordinal)
    {
        "budget",
        "resume_handoff",
        "skill",
        "memory",
        "contact_message",
        "sibling",
        "stream",
    };

    private static readonly Dictionary<string, string> CardAttrKey = new(StringComparer.Ordinal)
    {
        ["subagent_result"] = "name=\"",
        ["message"] = "from=\"",
        ["job_result"] = "id=\"",
        ["job_idle"] = "id=\"",
        ["schedule"] = "name=\"",
        ["reminder"] = "id=\"",
        ["desk"] = "agent=\"",
        ["advisory"] = "severity=\"",
        ["child_lost"] = "name=\"",
        ["child_stalled"] = "child=\"",
        ["peer_state"] = "child=\"",
        ["autoresearch"] = "slug=\"",
        ["cell_result"] = "run=\"",
    };

    public static readonly IReadOnlySet<string> CardTags = new HashSet<string>(CardAttrKey.Keys, StringComparer.Ordinal);

    public static readonly IReadOnlySet<string> KnownTags = new HashSet<string>(
        EngineNotices.Keys.Concat(HiddenTags).Concat(HarnessNotes.Keys).Concat(CardTags).Concat(SelfClosingTags).Concat(SpecialClassifiedTags),
        StringComparer.Ordinal);

    private static readonly Dictionary<string, string> AttachKindLabel = new(StringComparer.Ordinal)
    {
        ["note"] = "Note",
        ["knowledge"] = "Knowledge",
        ["artifact"] = "Artifact",
        ["session"] = "Chat",
        ["meeting"] = "Meeting",
        ["notebook"] = "Notebook",
        ["source"] = "Source",
        ["whiteboard"] = "Whiteboard",
        ["file"] = "File",
        ["terminal"] = "Terminal",
    };

    private static readonly string[] ToolPriorityKeys =
        { "command", "cmd", "path", "file_path", "query", "pattern", "url", "title", "name" };

    // MARK: - Public entry point

    /// <summary>Convert raw <see cref="TranscriptEntry"/> rows into display-ready <see cref="TranscriptRow"/> items.</summary>
    public static IReadOnlyList<TranscriptRow> Rows(IReadOnlyList<TranscriptEntry> entries, bool showNudges = false)
    {
        var outRows = new List<TranscriptRow>();
        foreach (var entry in entries)
        {
            if (entry.Context?.Removed == true) continue;
            outRows.AddRange(Convert(entry, showNudges));
        }
        return outRows;
    }

    /// <summary>Compact one-line summary for a tool call, matching Mac <c>TranscriptFilter.toolSummary</c>.</summary>
    public static string ToolSummary(string? name, JsonValue? args)
    {
        var toolName = string.IsNullOrEmpty(name) ? "tool" : name!;
        var detail = "";
        if (args is JsonValue.Object obj)
        {
            foreach (var key in ToolPriorityKeys)
            {
                if (obj.Members.TryGetValue(key, out var val) && val.AsString is { } s && s.Trim() is { Length: > 0 } trimmed)
                {
                    detail = trimmed.Replace("\n", " ");
                    break;
                }
            }
            if (detail.Length == 0)
            {
                foreach (var kv in obj.Members.OrderBy(kv => kv.Key, StringComparer.Ordinal))
                {
                    if (kv.Value.AsString is { } s && s.Trim() is { Length: > 0 } trimmed)
                    {
                        detail = trimmed.Replace("\n", " ");
                        break;
                    }
                }
            }
        }
        if (detail.Length > 64) detail = detail[..63] + "\u2026";
        return detail.Length == 0 ? $"\u25B8 {toolName}" : $"\u25B8 {toolName}  {detail}";
    }

    // MARK: - Per-entry conversion

    private static List<TranscriptRow> Convert(TranscriptEntry entry, bool showNudges)
    {
        switch (entry.Role)
        {
            case "user":
                return ConvertUser(entry, showNudges);
            case "assistant":
                if (entry.Text is not { } text || Trim(text).Length == 0) return new();
                return new() { new TranscriptRow.Assistant(text) };
            case "tool":
            {
                var outRows = new List<TranscriptRow>();
                if (entry.ResultOutput is { } rawOut && SplitRestart(rawOut).Restart is { } restart)
                    outRows.Add(RestartCard(restart));
                var toolName = entry.Name ?? "tool";
                var summary = ToolSummary(entry.Name, entry.Args);
                outRows.Add(new TranscriptRow.Tool(toolName, summary, entry.ResultIsError));
                return outRows;
            }
            case "error":
                return ConvertError(entry.Text ?? "");
            case "reasoning":
                return new();
            case "compacted":
                return new() { ConvertCompacted(entry) };
            case "interrupted":
                return new() { new TranscriptRow.Info("Interrupted \u2014 resuming", NonEmpty(Trim(entry.Text ?? ""))) };
            case "advisory":
                return ConvertTypedAdvisory(entry.Advisory);
            case "moved":
                if (entry.Moved is { } moved) return new() { MovedCard(MovedNoteFrom(moved)) };
                return new() { new TranscriptRow.Info("Session moved") };
            default:
                return new();
        }
    }

    private static List<TranscriptRow> ConvertError(string raw)
    {
        var trimmedStart = TrimStart(raw);
        if (trimmedStart.StartsWith("<message_file", StringComparison.Ordinal))
        {
            if (ParseFileNotice(raw) is { } file) return new() { FileCard(file, ended: true) };
            return new() { new TranscriptRow.Error("File notice (unreadable)") };
        }
        if (Trim(raw).Length == 0) return new();
        return new() { new TranscriptRow.Error(raw) };
    }

    private static TranscriptRow ConvertCompacted(TranscriptEntry entry)
    {
        var style = entry.Style ?? "";
        string title;
        if (entry.Epoch is { } epoch)
        {
            title = style == "clear"
                ? $"Context cleared (epoch {epoch})"
                : style.Length > 0
                    ? $"Context compacted (epoch {epoch} \u00B7 {style})"
                    : $"Context compacted (epoch {epoch})";
        }
        else
        {
            title = style == "clear" ? "Context cleared" : "Context compacted";
        }
        return new TranscriptRow.Info(title, entry.Summary is { } s ? NonEmpty(Trim(s)) : null);
    }

    private static List<TranscriptRow> ConvertTypedAdvisory(HistoryAdvisory? advisory)
    {
        var notes = (IReadOnlyList<HistoryAdvisoryNote>?)advisory?.Notes ?? Array.Empty<HistoryAdvisoryNote>();
        bool isConsultation = advisory?.Kind == "consultation" || advisory?.Question is not null;
        string title;
        if (isConsultation)
            title = advisory?.Question is { } q && NonEmpty(Trim(q)) is { } qt ? $"Consulted \u00B7 {qt}" : "Consulted";
        else if (notes.Count == 1)
            title = "Advisor note";
        else
            title = $"Advisor notes ({notes.Count})";

        var worst = WorstSeverity(notes.Select(n => n.Severity));
        string? body = notes.Count switch
        {
            0 => null,
            1 => NonEmpty(Trim(notes[0].Note)),
            _ => string.Join("\n", notes.Select(n => $"[{n.Severity}] {Trim(n.Note)}")),
        };
        return new() { new TranscriptRow.Card(TranscriptCardKind.Advisory, title, worst, body) };
    }

    // MARK: - User rows

    private static List<TranscriptRow> ConvertUser(TranscriptEntry entry, bool showNudges)
    {
        var raw = entry.Text ?? "";
        var prefixRows = new List<TranscriptRow>();

        var text = raw;
        if (SplitParentView(raw) is { } pv)
        {
            var lineWord = pv.Lines.Count == 1 ? "line" : "lines";
            prefixRows.Add(new TranscriptRow.Card(TranscriptCardKind.ParentView, "Parent's context", $"{pv.Lines.Count} {lineWord}"));
            text = TrimStart(pv.Remaining);
        }
        text = SplitTime(text);

        if ((entry.Vision ?? entry.Context?.Vision) is { } vision)
        {
            var stripped = StripVisionEnvelope(text);
            int count = vision.Observations?.Count ?? 0;
            var subtitle = count > 0 ? $"{count} {(count == 1 ? "image" : "images")}" : null;
            return new()
            {
                new TranscriptRow.Card(
                    TranscriptCardKind.Vision,
                    $"Vision observation \u00B7 {vision.VisionModel}",
                    subtitle,
                    NonEmpty(Trim(stripped)))
            };
        }

        if (entry.Peer is { } peer)
        {
            var (unwrappedText, contact, files) = UnwrapPeerBody(text);
            var subParts = new List<string>();
            if (contact is not null)
            {
                if (contact.Machine.Length > 0) subParts.Add(contact.Machine);
                if (contact.Cap.Length > 0) subParts.Add(CapWords(contact.Cap));
                if (contact.Export.Length > 0) subParts.Add(contact.Export);
            }
            else if (!string.IsNullOrEmpty(peer.ContactMode))
            {
                subParts.Add(peer.ContactMode!);
            }
            var outRows = new List<TranscriptRow>
            {
                new TranscriptRow.Card(
                    TranscriptCardKind.Peer,
                    $"Message from {peer.From}",
                    NonEmpty(string.Join(" \u00B7 ", subParts)),
                    NonEmpty(Trim(unwrappedText)))
            };
            foreach (var f in files) outRows.Add(FileCard(f, ended: false));
            return outRows;
        }

        var (cells, afterCells) = SplitLeadingCellResults(text);
        foreach (var cell in cells) prefixRows.Add(CellResultCard(cell));
        text = afterCells;
        if (cells.Count > 0 && Trim(text).Length == 0) return prefixRows;

        var (afterNotes, trailingNotes) = SplitTrailingHarnessNotes(text);
        var suffixRows = trailingNotes
            .Select(n => (TranscriptRow)new TranscriptRow.Info(HarnessNotes.TryGetValue(n.Note, out var t) ? t : n.Note, NonEmpty(n.Text)))
            .ToList();
        text = afterNotes;
        if (trailingNotes.Count > 0 && Trim(text).Length == 0)
        {
            prefixRows.AddRange(suffixRows);
            return prefixRows;
        }

        if (Classify(text) is { } classified)
        {
            var rows = new List<TranscriptRow>(prefixRows);
            var advisories = new List<(string Severity, string Note)>();
            foreach (var block in classified)
            {
                switch (block)
                {
                    case AdvisoryBlock a:
                        advisories.Add((a.Severity, a.Text));
                        break;
                    case SkillBlock sk:
                    {
                        var chips = sk.Names.Select(n => new TranscriptChip(TranscriptChipKind.Skill, n)).ToList();
                        rows.AddRange(ConvertUserBubble(sk.Words, entry.Channel, entry.Context, chips));
                        break;
                    }
                    case EngineNoticeBlock en:
                        if (showNudges)
                        {
                            var title = EngineNotices.TryGetValue(en.Notice, out var t) ? t : en.Notice;
                            rows.Add(new TranscriptRow.Card(TranscriptCardKind.EngineNotice, title, null, NonEmpty(en.Text)));
                        }
                        break;
                    case PeerBlock p:
                        rows.Add(new TranscriptRow.Card(TranscriptCardKind.Peer, $"Message from {p.From}", null, NonEmpty(p.Text)));
                        break;
                    case SubagentBlock sub:
                        rows.Add(new TranscriptRow.Card(TranscriptCardKind.Subagent, sub.Name, "Subagent", NonEmpty(sub.Text)));
                        break;
                    case JobBlock j:
                    {
                        var title = j.Command.Length == 0 ? $"Job {j.Id}" : $"{j.Id} \u00B7 {j.Command}";
                        var subParts = new List<string>();
                        if (j.Exit.Length > 0) subParts.Add($"exit {j.Exit}");
                        if (j.Secs.Length > 0) subParts.Add($"{j.Secs}s");
                        if (j.Pty) subParts.Add("pty");
                        rows.Add(new TranscriptRow.Card(TranscriptCardKind.Job, title, NonEmpty(string.Join(" \u00B7 ", subParts)), NonEmpty(j.Text)));
                        break;
                    }
                    case JobIdleBlock ji:
                    {
                        var titleParts = new List<string> { $"{ji.Id} idle {ji.Quiet}s" };
                        if (!string.IsNullOrEmpty(ji.Name)) titleParts.Add(ji.Name!);
                        else if (ji.Command.Length > 0) titleParts.Add(ji.Command);
                        rows.Add(new TranscriptRow.Card(TranscriptCardKind.JobIdle, string.Join(" \u00B7 ", titleParts), NonEmpty(ji.Why ?? ""), NonEmpty(ji.Text)));
                        break;
                    }
                    case ScheduleBlock sc:
                    {
                        var clock = Hhmm(sc.At);
                        var title = clock.Length == 0 ? sc.Name : $"{sc.Name} \u00B7 {clock}";
                        rows.Add(new TranscriptRow.Card(TranscriptCardKind.Schedule, title, sc.Quiet ? "quiet" : null, NonEmpty(sc.Text)));
                        break;
                    }
                    case ReminderBlock rm:
                    {
                        var afterStr = rm.After.Length == 0 ? "" : $"after {HumanSecs(rm.After)}";
                        var subParts = new List<string>();
                        if (afterStr.Length > 0) subParts.Add(afterStr);
                        if (rm.Late) subParts.Add("late");
                        rows.Add(new TranscriptRow.Card(TranscriptCardKind.Reminder, $"Reminder {rm.Id}", NonEmpty(string.Join(" \u00B7 ", subParts)), NonEmpty(rm.Text)));
                        break;
                    }
                    case DeskBlock d:
                        rows.Add(new TranscriptRow.Card(TranscriptCardKind.Desk, $"Desk \u00B7 {d.Agent}", "Charter & journal"));
                        break;
                    case WakeBlock w:
                    {
                        if (w.Anomaly is not null)
                        {
                            rows.Add(AnomalyCard(w.Anomaly, w.Task, w.Count));
                            break;
                        }
                        var titleParts = new List<string> { "Wake" };
                        if (!string.IsNullOrEmpty(w.Title)) titleParts.Add(w.Title!);
                        else if (!string.IsNullOrEmpty(w.Task)) titleParts.Add($"task {w.Task}");
                        else titleParts.Add(w.Reason);
                        var subParts = new List<string>();
                        if (w.Reason.Length > 0) subParts.Add(w.Reason);
                        if (w.Count is { } c) subParts.Add($"\u00D7{c}");
                        if (!string.IsNullOrEmpty(w.State)) subParts.Add(w.State!);
                        var shown = new List<string>();
                        if (w.Body is { } wb && NonEmpty(Trim(wb)) is { } wbt) shown.Add(wbt);
                        if (w.Comments is { } wc && NonEmpty(Trim(wc)) is { } wct) shown.Add($"Comments\n{wct}");
                        rows.Add(new TranscriptRow.Card(
                            TranscriptCardKind.Wake,
                            string.Join(" \u00B7 ", titleParts),
                            NonEmpty(string.Join(" \u00B7 ", subParts)),
                            NonEmpty(string.Join("\n\n", shown))));
                        break;
                    }
                    case ResumeBlock rs:
                    {
                        var title = rs.Restored ? "Resumed after restart" : "Restarted fresh";
                        var subParts = new List<string>();
                        if (rs.Clock.Length > 0) subParts.Add(rs.Clock);
                        if (rs.Previous is { } prev) subParts.Add($"previous {prev}");
                        rows.Add(new TranscriptRow.Card(TranscriptCardKind.Resume, title, NonEmpty(string.Join(" \u00B7 ", subParts)), NonEmpty(rs.Working ?? rs.Summary)));
                        break;
                    }
                    case ChildLostBlock cl:
                    {
                        var subParts = new[] { NonEmpty(cl.Why), NonEmpty(cl.Clock) }.OfType<string>();
                        rows.Add(new TranscriptRow.Card(TranscriptCardKind.ChildLost, $"Subagent lost \u00B7 {cl.Name}", NonEmpty(string.Join(" \u00B7 ", subParts)), NonEmpty(cl.Text)));
                        break;
                    }
                    case ChildStateBlock cs:
                    {
                        var wordStr = ChildWord(cs.Word);
                        var secsStr = cs.Secs.Length == 0 ? null : $"{(cs.Stalled ? "quiet" : "waited")} {HumanSecs(cs.Secs)}";
                        var lastStr = !string.IsNullOrEmpty(cs.Last) ? $"last: {cs.Last}" : null;
                        var subParts = new[] { secsStr, NonEmpty(cs.Clock), lastStr }.OfType<string>();
                        rows.Add(new TranscriptRow.Card(TranscriptCardKind.ChildState, $"{cs.Child} \u00B7 {wordStr}", NonEmpty(string.Join(" \u00B7 ", subParts)), NonEmpty(cs.Text)));
                        break;
                    }
                    case AutoresearchBlock ar:
                        rows.Add(new TranscriptRow.Card(TranscriptCardKind.Autoresearch, $"Autoresearch \u00B7 {ar.Slug}", NonEmpty(ar.Event), NonEmpty(ar.Text)));
                        break;
                    case CellResultBlock cr:
                        rows.Add(CellResultCard(cr.Cell));
                        break;
                    case MemoryBlock mem:
                        rows.Add(new TranscriptRow.Info(NonEmpty(mem.Text) ?? "Context trimmed"));
                        break;
                    case StreamNoteBlock sn:
                        rows.Add(new TranscriptRow.Info(sn.Title, sn.Text));
                        break;
                    case HarnessNoteBlock hn:
                        rows.Add(new TranscriptRow.Info(HarnessNotes.TryGetValue(hn.Note, out var ht) ? ht : hn.Note, NonEmpty(hn.Text)));
                        break;
                    case MovedBlock mv:
                        rows.Add(MovedCard(mv.Note));
                        break;
                    case EngineRestartBlock er:
                        rows.Add(RestartCard(er.Note));
                        break;
                    case ContactInboxBlock ci:
                    {
                        var subParts = new[] { NonEmpty(ci.Contact.Machine), NonEmpty(CapWords(ci.Contact.Cap)), NonEmpty(ci.Contact.Export) }.OfType<string>();
                        rows.Add(new TranscriptRow.Card(
                            TranscriptCardKind.ContactInbox,
                            $"Inbox for {(ci.Contact.Contact.Length == 0 ? "a contact" : ci.Contact.Contact)}",
                            NonEmpty(string.Join(" \u00B7 ", subParts)),
                            NonEmpty(ci.Message ?? ci.Note)));
                        break;
                    }
                    case ContactMessageBlock cm:
                    {
                        var subParts = new[] { NonEmpty(cm.Contact.Machine), NonEmpty(CapWords(cm.Contact.Cap)), NonEmpty(cm.Contact.Export) }.OfType<string>();
                        rows.Add(new TranscriptRow.Card(
                            TranscriptCardKind.ContactMessage,
                            cm.Contact.Contact.Length == 0 ? "Contact message" : cm.Contact.Contact,
                            NonEmpty(string.Join(" \u00B7 ", subParts)),
                            NonEmpty(cm.Text)));
                        break;
                    }
                    case FileBlock fb:
                        rows.Add(FileCard(fb.File, fb.Ended));
                        break;
                }
            }
            if (advisories.Count > 0)
            {
                var title = advisories.Count == 1 ? "Advisor note" : $"Advisor notes ({advisories.Count})";
                var worst = WorstSeverity(advisories.Select(a => a.Severity));
                var body = advisories.Count == 1
                    ? NonEmpty(advisories[0].Note)
                    : string.Join("\n", advisories.Select(a => $"[{a.Severity}] {a.Note}"));
                rows.Add(new TranscriptRow.Card(TranscriptCardKind.Advisory, title, worst, body));
            }
            rows.AddRange(suffixRows);
            return rows;
        }

        if (ParseMeetingLine(text) is { } meeting)
        {
            var res = new List<TranscriptRow>(prefixRows)
            {
                new TranscriptRow.Card(TranscriptCardKind.Meeting, $"Meeting \u00B7 {meeting.Label}", null, NonEmpty(Trim(meeting.Body)))
            };
            res.AddRange(suffixRows);
            return res;
        }
        if (ParseBroadcast(text) is { } broadcast)
        {
            var word = broadcast.Count == 1 ? "session" : "sessions";
            var res = new List<TranscriptRow>(prefixRows)
            {
                new TranscriptRow.Card(TranscriptCardKind.Broadcast, $"Broadcast \u00B7 {broadcast.Id}", $"{broadcast.Count} {word}", NonEmpty(Trim(broadcast.Text)))
            };
            res.AddRange(suffixRows);
            return res;
        }
        if (ParseAppInput(text) is { } app)
        {
            var sub = app.Action is { } act ? $"action {(act.Length <= 8 ? act : act[..8])}" : null;
            var res = new List<TranscriptRow>(prefixRows)
            {
                new TranscriptRow.Card(TranscriptCardKind.AppInput, $"App \u00B7 {app.Name} v{app.Version}", sub, NonEmpty(Trim(app.Message)))
            };
            res.AddRange(suffixRows);
            return res;
        }

        var bubble = new List<TranscriptRow>(prefixRows);
        bubble.AddRange(ConvertUserBubble(text, entry.Channel, entry.Context, new List<TranscriptChip>()));
        bubble.AddRange(suffixRows);
        return bubble;
    }

    private static List<TranscriptRow> ConvertUserBubble(string rawText, HistoryChannel? channel, HistoryContext? context, List<TranscriptChip> leadingChips)
    {
        var chips = new List<TranscriptChip>(leadingChips);

        var origin = OriginOf(rawText, channel);
        if (origin is not null) chips.Add(new TranscriptChip(TranscriptChipKind.Channel, OriginLabel(origin)));
        var afterChannel = ShownText(rawText, channel);

        var (attachRefs, afterAttach) = ParseAttachments(afterChannel);
        foreach (var r in attachRefs)
        {
            var kindLabel = AttachKindLabel.TryGetValue(r.Kind, out var kl) ? kl : Capitalize(r.Kind);
            var detail = r.Meta.Length == 0 ? kindLabel : $"{kindLabel} \u00B7 {r.Meta}";
            chips.Add(new TranscriptChip(TranscriptChipKind.Attachment, r.Title, detail));
        }

        string? caption = null;
        var body = afterAttach;
        if (ParseVoiceNote(afterAttach) is { } vn)
        {
            caption = $"Voice note \u00B7 {vn.Secs} s";
            body = vn.Body;
        }
        else if (ParseSpoken(afterAttach) is { } sp)
        {
            caption = $"Spoken \u00B7 {sp.Secs} s{(sp.Interrupted ? " \u00B7 cut in" : "")}";
            body = sp.Text;
        }
        else if (ParseCommand(afterAttach) is { } cmd)
        {
            caption = cmd.Secs is { } secs ? $"Command \u00B7 {secs} s" : "Command";
            body = cmd.Body;
        }

        if (caption is null && ParseBoardAsk(body) is { } ask)
        {
            var place = FormatBoardPlace(ask.Ref);
            return new()
            {
                new TranscriptRow.Card(
                    TranscriptCardKind.BoardAsk,
                    $"Board \u00B7 {place}",
                    ask.Quote is { } q ? NonEmpty(Trim(q)) : null,
                    NonEmpty(ask.Question))
            };
        }

        var (words, screens, tokens) = ParseScreenLines(body);
        foreach (var tok in tokens)
            chips.Add(new TranscriptChip(tok.IsDocument ? TranscriptChipKind.Document : TranscriptChipKind.Image, tok.Name));
        foreach (var sc in screens)
            chips.Add(new TranscriptChip(TranscriptChipKind.Screen, sc.Label, sc.Detail));

        if (tokens.Count == 0 && context?.Attachments is { } attachments)
        {
            foreach (var att in attachments)
            {
                if (att.Removed == true || string.IsNullOrEmpty(att.Name)) continue;
                bool isImg = att.Mime?.StartsWith("image/", StringComparison.Ordinal) == true;
                chips.Add(new TranscriptChip(isImg ? TranscriptChipKind.Image : TranscriptChipKind.Attachment, att.Name!));
            }
        }

        if (words.Length > 0 && (origin?.Via == "slack" || ContainsSharedHeader(words)))
        {
            var segments = ParseShared(words, allowAttachment: origin?.Via == "slack");
            if (segments.Any(s => s is not TextSegment))
            {
                var outRows = new List<TranscriptRow>();
                var pendingChips = chips;
                var pendingCaption = caption;
                foreach (var seg in segments)
                {
                    switch (seg)
                    {
                        case TextSegment ts:
                        {
                            var cleaned = Trim(ts.Text);
                            if (cleaned.Length > 0)
                            {
                                outRows.Add(new TranscriptRow.User(cleaned, pendingChips.ToValueList(), pendingCaption));
                                pendingChips = new();
                                pendingCaption = null;
                            }
                            break;
                        }
                        case SharedSegment ss:
                        {
                            if (pendingChips.Count > 0 || pendingCaption is not null)
                            {
                                outRows.Add(new TranscriptRow.User("", pendingChips.ToValueList(), pendingCaption));
                                pendingChips = new();
                                pendingCaption = null;
                            }
                            var m = ss.Message;
                            var prefix = m.Forwarded ? "Forwarded" : "Linked";
                            var subParts = new List<string>();
                            if (m.Channel is { } ch) subParts.Add($"#{ch}");
                            if (m.Time is { } tm) subParts.Add(tm);
                            if (m.Files is { } fl) subParts.Add($"files: {fl}");
                            outRows.Add(new TranscriptRow.Card(
                                TranscriptCardKind.SharedMessage,
                                $"{prefix} \u00B7 {m.Author}",
                                NonEmpty(string.Join(" \u00B7 ", subParts)),
                                NonEmpty(CleanMrkdwn(m.Body))));
                            break;
                        }
                        case AttachmentSegment att:
                        {
                            var label = string.Join(" \u00B7 ", new[] { att.From, NonEmpty(att.Text) ?? "attachment" }.OfType<string>());
                            pendingChips.Add(new TranscriptChip(TranscriptChipKind.Attachment, label));
                            break;
                        }
                    }
                }
                if (pendingChips.Count > 0 || pendingCaption is not null)
                    outRows.Add(new TranscriptRow.User("", pendingChips.ToValueList(), pendingCaption));
                return outRows;
            }
        }

        if (words.Length == 0 && chips.Count == 0 && caption is null) return new();
        return new() { new TranscriptRow.User(words, chips.ToValueList(), caption) };
    }

    // MARK: - Internal classified types

    private sealed record CellResult(string Run, string? Name, string? Label, string? Cell, string Exit, string Secs, string Text);
    private sealed record ContactMeta(string Contact, string Machine, string Export, string Cap);
    private sealed record FileNote(string From, string Message, string Name, string Type, string State, string Holder, string Id, int? Bytes, string? Saved, string? Reason);
    private sealed record MovedNote(string To, string From, string Os, string Cwd, bool CwdMissing, string? CwdWas, string Clock, int JobsLeft, string Runtime, string Approvals, bool Messaging, bool Pending);
    private sealed record RestartNote(string Clock, int After, string Cause, string? From, string? To, int Replayed, int Interrupted);
    private sealed record AnomalyFields(string Agent, string Rule, int Value, int Threshold, int WindowMs, List<string> Sessions, List<string> StaleDoing);
    private sealed record AnomalyBlock(string Text, AnomalyFields? Fields);

    private abstract record ClassifiedBlock;
    private sealed record SkillBlock(List<string> Names, string Words) : ClassifiedBlock;
    private sealed record PeerBlock(string From, string Text) : ClassifiedBlock;
    private sealed record SubagentBlock(string Name, string Text) : ClassifiedBlock;
    private sealed record JobBlock(string Id, string Command, string Exit, string Secs, bool Pty, string Text) : ClassifiedBlock;
    private sealed record JobIdleBlock(string Id, string Command, string? Name, string Quiet, string? Why, string Text) : ClassifiedBlock;
    private sealed record ScheduleBlock(string Name, string At, bool Quiet, string Text) : ClassifiedBlock;
    private sealed record ReminderBlock(string Id, string After, bool Late, string Text) : ClassifiedBlock;
    private sealed record DeskBlock(string Agent, string Charter, string Journal, string Manual) : ClassifiedBlock;
    private sealed record WakeBlock(string? Task, string? Title, string Reason, int? Count, string? State, string? Body, string? Comments, AnomalyBlock? Anomaly) : ClassifiedBlock;
    private sealed record AdvisoryBlock(string Severity, string Text) : ClassifiedBlock;
    private sealed record EngineNoticeBlock(string Notice, string Text) : ClassifiedBlock;
    private sealed record ResumeBlock(bool Restored, string Clock, string? Working, string? Previous, string Summary) : ClassifiedBlock;
    private sealed record ChildLostBlock(string Name, string Clock, string Why, string Text) : ClassifiedBlock;
    private sealed record ChildStateBlock(bool Stalled, string Child, string Word, string Secs, string? Last, string Clock, string Text) : ClassifiedBlock;
    private sealed record AutoresearchBlock(string Slug, string Event, string Text) : ClassifiedBlock;
    private sealed record CellResultBlock(CellResult Cell) : ClassifiedBlock;
    private sealed record MemoryBlock(string Text) : ClassifiedBlock;
    private sealed record StreamNoteBlock(string Title, string Text) : ClassifiedBlock;
    private sealed record HarnessNoteBlock(string Note, string Text) : ClassifiedBlock;
    private sealed record MovedBlock(MovedNote Note) : ClassifiedBlock;
    private sealed record EngineRestartBlock(RestartNote Note) : ClassifiedBlock;
    private sealed record ContactInboxBlock(ContactMeta Contact, string Note, string? Message) : ClassifiedBlock;
    private sealed record ContactMessageBlock(ContactMeta Contact, string Note, string Text) : ClassifiedBlock;
    private sealed record FileBlock(FileNote File, bool Ended) : ClassifiedBlock;

    // MARK: - Core classifier (`injected.ts` `classify`)

    private static List<ClassifiedBlock>? Classify(string text)
    {
        var rest = TrimStart(text);
        if (rest.Length == 0) return null;

        if (rest.StartsWith("<skill name=\"", StringComparison.Ordinal))
        {
            var names = new List<string>();
            const string prefix = "<skill name=\"";
            while (rest.StartsWith(prefix, StringComparison.Ordinal))
            {
                int at = rest.IndexOf("\">", prefix.Length, StringComparison.Ordinal);
                if (at < 0) return null;
                int end = rest.IndexOf("</skill>", at + 2, StringComparison.Ordinal);
                if (end < 0) return null;
                names.Add(rest[prefix.Length..at]);
                rest = TrimStart(rest[(end + "</skill>".Length)..]);
            }
            return new() { new SkillBlock(names, Trim(rest)) };
        }

        var outBlocks = new List<ClassifiedBlock>();
        while (rest.Length > 0)
        {
            if (rest.StartsWith("<sibling ", StringComparison.Ordinal) || rest.StartsWith("<stream ", StringComparison.Ordinal))
            {
                int nl = rest.IndexOf('\n');
                var line = nl >= 0 ? rest[..nl] : rest;
                if (ParseStreamNote(line) is not { } note) return null;
                outBlocks.Add(note);
                rest = nl >= 0 ? TrimStart(rest[(nl + 1)..]) : "";
                continue;
            }
            if (rest.StartsWith("Wake: ", StringComparison.Ordinal))
            {
                if (ParseWake(TrimEnd(rest)) is not { } w) return null;
                outBlocks.Add(w);
                break;
            }
            if (ReSelfClosing.Match(rest) is { Success: true } sm)
            {
                var selfName = sm.Groups[1].Value;
                int end = rest.IndexOf("/>", StringComparison.Ordinal);
                if (end < 0) return null;
                var tag = rest[..(end + 2)];
                rest = TrimStart(rest[(end + 2)..]);
                switch (selfName)
                {
                    case "message_file":
                    {
                        if (ParseFileTag(tag) is not { } file) return null;
                        var hm = ReFileHint.Match(rest);
                        var hint = hm.Success ? hm.Value : "";
                        bool isEnded = ReFileEnded.IsMatch(hint);
                        outBlocks.Add(new FileBlock(file, isEnded));
                        if (hm.Success) rest = TrimStart(rest[hm.Length..]);
                        break;
                    }
                    case "contact_inbox":
                    {
                        var nm = ReInboxNote.Match(rest);
                        var note = nm.Success ? Trim(nm.Value) : "";
                        if (nm.Success) rest = TrimStart(rest[nm.Length..]);
                        var words = rest.StartsWith("<", StringComparison.Ordinal) ? null : NonEmpty(TrimEnd(rest));
                        outBlocks.Add(new ContactInboxBlock(ParseContactMeta(tag), note, words));
                        if (words is not null) rest = "";
                        break;
                    }
                    case "session_moved":
                        outBlocks.Add(new MovedBlock(ParseMovedTag(tag)));
                        break;
                    case "engine_restart":
                        outBlocks.Add(new EngineRestartBlock(ParseRestartTag(tag)));
                        break;
                    default:
                        return null;
                }
                continue;
            }

            if (rest.StartsWith("<contact_message ", StringComparison.Ordinal))
            {
                const string closeCm = "</contact_message>";
                int gtCm = rest.IndexOf('>');
                int endCm = rest.LastIndexOf(closeCm, StringComparison.Ordinal);
                if (gtCm < 0 || endCm <= gtCm) return null;
                var tag = rest[..(gtCm + 1)];
                var body = rest[(gtCm + 1)..endCm];
                if (body.StartsWith("\n", StringComparison.Ordinal)) body = body[1..];
                body = TrimEnd(body);
                var nm = ReMessageNote.Match(body);
                var note = nm.Success ? Trim(nm.Value) : "";
                var words = nm.Success ? body[nm.Length..] : body;
                outBlocks.Add(new ContactMessageBlock(ParseContactMeta(tag), note, words));
                rest = TrimStart(rest[(endCm + closeCm.Length)..]);
                continue;
            }

            if (!rest.StartsWith("<", StringComparison.Ordinal)) return null;
            int gt = rest.IndexOf('>');
            if (gt < 0) return null;
            var open = rest[1..gt];
            int sp = open.IndexOf(' ');
            var name = sp >= 0 ? open[..sp] : open;
            CardAttrKey.TryGetValue(name, out var key);
            bool isHidden = HiddenTags.Contains(name);
            string? notice = EngineNotices.ContainsKey(open) ? open : (name == "budget" ? "budget" : null);
            bool isMemory = open == "memory";
            string? harnessNote = HarnessNotes.ContainsKey(open) ? open : null;

            if (key is null && !isHidden && notice is null && name != "resume_handoff" && !isMemory && harnessNote is null)
                return null;

            var close = $"</{name}>";
            int endIdx = rest.IndexOf(close, gt + 1, StringComparison.Ordinal);
            if (endIdx < 0) return null;

            if (isHidden)
            {
                rest = TrimStart(rest[(endIdx + close.Length)..]);
                continue;
            }

            var rawInner = rest[(gt + 1)..endIdx];
            if (notice is not null)
            {
                var body = Trim(rawInner);
                if (notice == "todo_continue")
                    body = body.Replace("&lt;", "<").Replace("&gt;", ">").Replace("&amp;", "&");
                outBlocks.Add(new EngineNoticeBlock(notice, body));
            }
            else if (isMemory)
            {
                outBlocks.Add(new MemoryBlock(Trim(rawInner)));
            }
            else if (harnessNote is not null)
            {
                outBlocks.Add(new HarnessNoteBlock(harnessNote, Trim(rawInner)));
            }
            else if (name == "resume_handoff")
            {
                outBlocks.Add(ParseResume(Trim(rawInner)));
            }
            else if (key is not null)
            {
                if (Attr(open, key) is not { } from) return null;
                var body = rawInner;
                if (body.StartsWith("\n", StringComparison.Ordinal)) body = body[1..];
                body = TrimEnd(body);

                switch (name)
                {
                    case "job_result":
                        outBlocks.Add(new JobBlock(
                            from,
                            UnescapeXml(Attr(open, "command=\"") ?? ""),
                            Attr(open, "exit=\"") ?? "",
                            Attr(open, "secs=\"") ?? "",
                            Attr(open, "pty=\"") == "true",
                            body));
                        break;
                    case "job_idle":
                    {
                        var jobName = Attr(open, "name=\"") is { } jn ? UnescapeXml(jn) : null;
                        var why = Attr(open, "why=\"") is { Length: > 0 } w ? UnescapeXml(w) : null;
                        outBlocks.Add(new JobIdleBlock(from, UnescapeXml(Attr(open, "command=\"") ?? ""), jobName, Attr(open, "quiet=\"") ?? "", why, body));
                        break;
                    }
                    case "schedule":
                        outBlocks.Add(new ScheduleBlock(from, Attr(open, "at=\"") ?? "", Attr(open, "quiet=\"") == "true", body));
                        break;
                    case "reminder":
                        outBlocks.Add(new ReminderBlock(from, Attr(open, "after=\"") ?? "", Attr(open, "late=\"") == "true", body));
                        break;
                    case "message":
                        outBlocks.Add(new PeerBlock(from, body));
                        break;
                    case "advisory":
                        outBlocks.Add(new AdvisoryBlock(from is "concern" or "blocker" ? from : "nit", UnescapeXml(Trim(body))));
                        break;
                    case "child_lost":
                        outBlocks.Add(new ChildLostBlock(UnescapeXml(from), Attr(open, "at=\"") ?? "", UnescapeXml(Attr(open, "why=\"") ?? ""), Trim(body)));
                        break;
                    case "child_stalled" or "peer_state":
                    {
                        bool stalled = name == "child_stalled";
                        var last = stalled && Attr(open, " last=\"") is { Length: > 0 } lv ? UnescapeXml(lv) : null;
                        outBlocks.Add(new ChildStateBlock(
                            stalled,
                            UnescapeXml(from),
                            Attr(open, stalled ? " phase=\"" : " state=\"") ?? "",
                            Attr(open, stalled ? " quiet_secs=\"" : " since_secs=\"") ?? "",
                            last,
                            Attr(open, " at=\"") ?? "",
                            Trim(body)));
                        break;
                    }
                    case "autoresearch":
                        outBlocks.Add(new AutoresearchBlock(UnescapeXml(from), UnescapeXml(Attr(open, "event=\"") ?? ""), Trim(body)));
                        break;
                    case "cell_result":
                        outBlocks.Add(new CellResultBlock(ParseCellResult(open, from, body)));
                        break;
                    case "desk":
                    {
                        int jEnd = body.IndexOf("</journal>", StringComparison.Ordinal);
                        var manual = jEnd >= 0 ? Trim(body[(jEnd + "</journal>".Length)..]) : "";
                        outBlocks.Add(new DeskBlock(from, InnerTag(body, "charter"), InnerTag(body, "journal"), manual));
                        break;
                    }
                    default:
                        outBlocks.Add(new SubagentBlock(from, body));
                        break;
                }
            }

            rest = TrimStart(rest[(endIdx + close.Length)..]);
        }
        return outBlocks;
    }

    private static ClassifiedBlock? ParseStreamNote(string line)
    {
        var trimmed = line.EndsWith('\r') ? line[..^1] : line;
        if (ReSiblingNote.Match(trimmed) is { Success: true } sm && Trim(sm.Groups[2].Value) is { Length: > 0 } sb)
            return new StreamNoteBlock($"Sibling {sm.Groups[1].Value}", sb);
        if (ReStreamDone.Match(trimmed) is { Success: true } dm && Trim(dm.Groups[2].Value) is { Length: > 0 } db)
            return new StreamNoteBlock($"Stream {dm.Groups[1].Value} done", db);
        return null;
    }

    // MARK: - Peer body unwrapping

    private static (string Text, ContactMeta? Contact, List<FileNote> Files) UnwrapPeerBody(string text)
    {
        if (Classify(text) is { } cls)
        {
            var files = cls.OfType<FileBlock>().Select(f => f.File).ToList();
            var nonFiles = cls.Where(b => b is not FileBlock).ToList();
            if (nonFiles.Count == 1)
            {
                if (nonFiles[0] is PeerBlock pb) return (pb.Text, null, files);
                if (nonFiles[0] is ContactMessageBlock cm) return (cm.Text, cm.Contact, files);
            }
            else if (nonFiles.Count == 2 && nonFiles[0] is ContactInboxBlock ci && ci.Message is null && nonFiles[1] is PeerBlock pb2)
            {
                return (pb2.Text, ci.Contact, files);
            }
        }

        var trimmed = TrimStart(text);
        if (trimmed.StartsWith("<message ", StringComparison.Ordinal))
        {
            int gt = trimmed.IndexOf('>');
            int end = trimmed.LastIndexOf("</message>", StringComparison.Ordinal);
            if (gt >= 0 && end > gt)
            {
                var body = trimmed[(gt + 1)..end];
                if (body.StartsWith("\n", StringComparison.Ordinal)) body = body[1..];
                body = TrimEnd(body);
                var trailing = TrimStart(trimmed[(end + "</message>".Length)..]);
                var files = (Classify(trailing) ?? new()).OfType<FileBlock>().Select(f => f.File).ToList();
                return (body, null, files);
            }
        }

        return (WithoutFileNotes(text), null, new());
    }

    // MARK: - Parent view, time, restart, leading cell_result, trailing harness notes

    private static (List<string> Lines, string Remaining)? SplitParentView(string text)
    {
        var t = TrimStart(text);
        const string open = "<chat>\n";
        if (!t.StartsWith(open, StringComparison.Ordinal)) return null;
        int end = t.IndexOf("</chat>", open.Length, StringComparison.Ordinal);
        if (end < 0) return null;
        var body = t[open.Length..end];
        var lines = new List<string>();
        foreach (var line in body.Split('\n'))
        {
            if (line.Length == 0) continue;
            if (!ReParentViewLine.IsMatch(line)) return null;
            lines.Add(line);
        }
        return (lines, t[(end + "</chat>".Length)..]);
    }

    private static string SplitTime(string text)
    {
        var t = TrimStart(text);
        if (!t.StartsWith("<time ", StringComparison.Ordinal)) return text;
        int end = t.IndexOf("/>", StringComparison.Ordinal);
        if (end < 0) return text;
        var rest = t[(end + 2)..];
        if (rest.StartsWith("\n", StringComparison.Ordinal)) rest = rest[1..];
        return rest;
    }

    private static (string Text, RestartNote? Restart) SplitRestart(string output)
    {
        var t = SplitTime(output);
        if (!t.StartsWith("<engine_restart ", StringComparison.Ordinal)) return (t, null);
        int end = t.IndexOf("/>", StringComparison.Ordinal);
        if (end < 0) return (t, null);
        var note = ParseRestartTag(t[..(end + 2)]);
        var rest = t[(end + 2)..];
        if (rest.StartsWith("\n", StringComparison.Ordinal)) rest = rest[1..];
        return (SplitTime(rest), note);
    }

    private static (List<CellResult> Cells, string Remaining) SplitLeadingCellResults(string text)
    {
        var cells = new List<CellResult>();
        const string close = "</cell_result>";
        var rest = text;
        while (true)
        {
            var s = TrimStart(rest);
            if (!s.StartsWith("<cell_result ", StringComparison.Ordinal)) break;
            int gt = s.IndexOf('>');
            if (gt < 0) break;
            int end = s.IndexOf(close, gt + 1, StringComparison.Ordinal);
            if (end < 0) break;
            var open = s[1..gt];
            if (Attr(open, "run=\"") is not { } run) break;
            var body = s[(gt + 1)..end];
            if (body.StartsWith("\n", StringComparison.Ordinal)) body = body[1..];
            cells.Add(ParseCellResult(open, run, TrimEnd(body)));
            rest = s[(end + close.Length)..];
        }
        return (cells, cells.Count == 0 ? text : TrimStart(rest));
    }

    private static (string Remaining, List<(string Note, string Text)> Notes) SplitTrailingHarnessNotes(string text)
    {
        var reversed = new List<(string Note, string Text)>();
        var rest = text;
        var tagNames = HarnessNotes.Keys.OrderBy(k => k, StringComparer.Ordinal).ToArray();
        while (true)
        {
            var s = TrimEnd(rest);
            bool matched = false;
            foreach (var tag in tagNames)
            {
                var close = $"</{tag}>";
                if (!s.EndsWith(close, StringComparison.Ordinal)) continue;
                int closeStart = s.Length - close.Length;
                var open = $"<{tag}>";
                int openIdx = s.LastIndexOf(open, closeStart, StringComparison.Ordinal);
                if (openIdx < 0) continue;
                bool atLineStart = openIdx == 0 || s[openIdx - 1] is '\n' or '\r';
                if (!atLineStart) continue;
                var body = s[(openIdx + open.Length)..closeStart];
                if (body.Contains(close, StringComparison.Ordinal)) continue;
                reversed.Add((tag, Trim(body)));
                rest = s[..openIdx];
                matched = true;
                break;
            }
            if (!matched) break;
        }
        if (reversed.Count == 0) return (text, new());
        reversed.Reverse();
        return (TrimEnd(rest), reversed);
    }

    private static CellResult ParseCellResult(string open, string run, string body) => new(
        run,
        Attr(open, " name=\"") is { } n ? UnescapeXml(n) : null,
        Attr(open, " label=\"") is { } l ? UnescapeXml(l) : null,
        Attr(open, " cell=\""),
        Attr(open, " exit=\"") ?? "",
        Attr(open, " secs=\"") ?? "",
        body);

    private static TranscriptRow CellResultCard(CellResult c)
    {
        var target = c.Label ?? c.Name ?? (c.Cell is { } cell ? $"#{cell}" : c.Run);
        var subParts = new List<string>();
        if (c.Exit.Length > 0) subParts.Add($"exit {c.Exit}");
        if (c.Secs.Length > 0) subParts.Add($"{c.Secs}s");
        return new TranscriptRow.Card(TranscriptCardKind.CellResult, $"Cell \u00B7 {target}", NonEmpty(string.Join(" \u00B7 ", subParts)), NonEmpty(c.Text));
    }

    // MARK: - Specific block parsers

    private static ClassifiedBlock? ParseWake(string text)
    {
        var m = ReWake.Match(text);
        if (!m.Success) return null;
        var id = GroupOrNull(m, 1);
        var title = GroupOrNull(m, 2);
        var reason = GroupOrNull(m, 3) ?? "";
        int? count = GroupOrNull(m, 4) is { } cs && int.TryParse(cs, NumberStyles.Integer, CultureInfo.InvariantCulture, out var ci) ? ci : null;
        var open = GroupOrNull(m, 5) ?? "";
        var body = GroupOrNull(m, 6);
        var comments = GroupOrNull(m, 8);
        var anomaly = GroupOrNull(m, 9) is { } an ? ParseAnomaly(an) : null;
        var state = body is not null ? Attr(open, "state=\"") : null;
        return new WakeBlock(id, title, reason, count, state, body, comments, anomaly);
    }

    private static AnomalyBlock ParseAnomaly(string text)
    {
        var lines = text.Split('\n');
        string? Line(string key)
        {
            var prefix = $"- {key}: ";
            var hit = lines.FirstOrDefault(l => l.StartsWith(prefix, StringComparison.Ordinal));
            return hit is null ? null : hit[prefix.Length..];
        }
        List<string> List(string? raw)
        {
            if (string.IsNullOrEmpty(raw) || raw == "(none)") return new();
            return raw.Split(", ").ToList();
        }

        var agentMatch = ReAnomalyAgent.Match(text);
        var rule = Line("rule");
        var vtRaw = Line("value");
        var vt = vtRaw is not null ? ReAnomalyValueThreshold.Match(vtRaw) : Match.Empty;
        var windowRaw = Line("window_ms");
        var sessionsRaw = Line("sessions");
        if (!agentMatch.Success || rule is null || !ReAnomalyRule.IsMatch(rule) || !vt.Success
            || !int.TryParse(vt.Groups[1].Value, NumberStyles.Integer, CultureInfo.InvariantCulture, out var val)
            || !int.TryParse(vt.Groups[2].Value, NumberStyles.Integer, CultureInfo.InvariantCulture, out var threshold)
            || windowRaw is null || !ReAnomalyDigits.IsMatch(windowRaw)
            || !int.TryParse(windowRaw, NumberStyles.Integer, CultureInfo.InvariantCulture, out var windowMs)
            || sessionsRaw is null)
        {
            return new AnomalyBlock(text, null);
        }

        return new AnomalyBlock(text, new AnomalyFields(agentMatch.Groups[1].Value, rule, val, threshold, windowMs, List(sessionsRaw), List(Line("stale_doing"))));
    }

    private static (string Label, string Title) AnomalyRuleInfo(string rule, string agent) => rule switch
    {
        "spawns" => ("Subagent spawns", $"{agent} is over its spawns limit"),
        "live_children" => ("Live subagents", $"{agent} has too many live subagents"),
        "model_calls" => ("Model calls", $"{agent} is over its model call limit"),
        "tokens" => ("Tokens", $"{agent} is over its token limit"),
        "tool_errors" => ("Tool errors", $"{agent} is over its tool error limit"),
        "stale_doing" => ("Tasks doing with no progress", $"{agent} has stale doing tasks"),
        "repeated_calls" => ("Repeated identical tool calls", $"{agent} keeps repeating the same tool call"),
        _ => (rule.Replace('_', ' '), $"{agent} tripped its {rule} rule"),
    };

    private static TranscriptRow AnomalyCard(AnomalyBlock anomaly, string? task, int? count)
    {
        var taskPart = task is not null ? $"task {(task.Length <= 6 ? task : task[^6..])}" : "no task";
        var countPart = count is > 1 ? $"\u00D7{count}" : null;
        if (anomaly.Fields is not { } f)
        {
            var subs = new[] { countPart, "team health", $"wake, {taskPart}" }.OfType<string>();
            return new TranscriptRow.Card(TranscriptCardKind.Anomaly, "Anomaly", string.Join(" \u00B7 ", subs), NonEmpty(Trim(anomaly.Text)));
        }
        var (label, title) = AnomalyRuleInfo(f.Rule, f.Agent);
        var subParts = new[] { "Anomaly", countPart, "team health", $"wake, {taskPart}" }.OfType<string>();
        var sessionsText = f.Sessions.Count == 0 ? "none" : string.Join(" \u00B7 ", f.Sessions.Select(s => s.Length <= 8 ? s : s[..8]));
        var bodyLines = new List<string>
        {
            $"Agent: {f.Agent}",
            $"Rule: {label} ({f.Rule})",
            $"Value: {f.Value} against a threshold of {f.Threshold}",
            $"Window: last {HumanSecs(f.WindowMs / 1000)}",
            $"Sessions: {sessionsText}",
        };
        if (f.StaleDoing.Count > 0) bodyLines.Add($"Tasks: {string.Join(", ", f.StaleDoing)}");
        return new TranscriptRow.Card(TranscriptCardKind.Anomaly, title, string.Join(" \u00B7 ", subParts), string.Join("\n", bodyLines));
    }

    private static ClassifiedBlock ParseResume(string text)
    {
        if (ReResumeRestored.Match(text) is { Success: true } m)
            return new ResumeBlock(true, GroupOrNull(m, 1) ?? "", GroupOrNull(m, 2), null, text);
        var fresh = ReResumeFresh.Match(text);
        return new ResumeBlock(false, fresh.Success ? GroupOrNull(fresh, 1) ?? "" : "", null, fresh.Success ? GroupOrNull(fresh, 2) : null, text);
    }

    private static FileNote? ParseFileTag(string tag)
    {
        var a = TagAttrs(tag);
        if (!a.TryGetValue("holder", out var holder) || holder.Length == 0) return null;
        if (!a.TryGetValue("file", out var file) || file.Length == 0) return null;
        if (!a.TryGetValue("name", out var name) || name.Length == 0) return null;
        if (!a.TryGetValue("state", out var state) || state is not ("receiving" or "received" or "failed")) return null;
        int? bytes = a.TryGetValue("bytes", out var bs) && int.TryParse(bs, NumberStyles.Integer, CultureInfo.InvariantCulture, out var bv) ? bv : null;
        return new FileNote(
            a.GetValueOrDefault("from", ""),
            a.GetValueOrDefault("message", ""),
            name,
            a.GetValueOrDefault("type", ""),
            state,
            holder,
            file,
            bytes,
            a.GetValueOrDefault("saved"),
            a.GetValueOrDefault("reason"));
    }

    private static FileNote? ParseFileNotice(string text) =>
        Classify(text) is { Count: 1 } cls && cls[0] is FileBlock fb ? fb.File : null;

    private static string WithoutFileNotes(string text)
    {
        var kept = text.Split('\n').Where(line =>
        {
            if (line.StartsWith("<message_file ", StringComparison.Ordinal) && line.EndsWith("/>", StringComparison.Ordinal) && ParseFileTag(line) is not null)
                return false;
            if (ReFileHint.IsMatch(line)) return false;
            return true;
        });
        return TrimEnd(string.Join("\n", kept));
    }

    private static ContactMeta ParseContactMeta(string tag)
    {
        var a = TagAttrs(tag);
        return new ContactMeta(a.GetValueOrDefault("contact", ""), a.GetValueOrDefault("machine", ""), a.GetValueOrDefault("export", ""), a.GetValueOrDefault("cap", ""));
    }

    private static MovedNote ParseMovedTag(string tag)
    {
        var a = TagAttrs(tag);
        int jobsLeft = a.TryGetValue("jobs_left", out var jl) && int.TryParse(jl, NumberStyles.Integer, CultureInfo.InvariantCulture, out var jv) ? jv : 0;
        return new MovedNote(
            a.GetValueOrDefault("to", ""),
            a.GetValueOrDefault("from", ""),
            a.GetValueOrDefault("os", ""),
            a.GetValueOrDefault("cwd", ""),
            a.GetValueOrDefault("cwd_missing") == "true",
            a.GetValueOrDefault("cwd_was"),
            a.GetValueOrDefault("at", ""),
            jobsLeft,
            a.GetValueOrDefault("runtime", ""),
            a.GetValueOrDefault("approvals", ""),
            a.GetValueOrDefault("messaging") != "off",
            a.GetValueOrDefault("pending") == "true");
    }

    private static MovedNote MovedNoteFrom(HistoryMoved m)
    {
        var clock = "";
        if (m.At is { } at && at.IndexOf('T') is var tIdx && tIdx >= 0)
        {
            var afterT = at[(tIdx + 1)..];
            clock = afterT.Length <= 8 ? afterT : afterT[..8];
        }
        var osDisplay = !string.IsNullOrEmpty(m.OsName) ? m.OsName! : (m.Os ?? "");
        return new MovedNote(
            m.To ?? "",
            m.From ?? "",
            osDisplay,
            m.Cwd ?? "",
            m.CwdMissing ?? false,
            m.CwdWas,
            clock,
            (int)(m.JobsLeft ?? 0),
            m.Runtime ?? "",
            m.Approvals ?? "",
            m.Messaging ?? true,
            m.Pending ?? false);
    }

    private static RestartNote ParseRestartTag(string tag)
    {
        var a = TagAttrs(tag);
        var afterRaw = a.GetValueOrDefault("after", "").Replace("s", "");
        int after = int.TryParse(afterRaw, NumberStyles.Integer, CultureInfo.InvariantCulture, out var av) ? av : 0;
        int replayed = a.TryGetValue("replayed", out var rp) && int.TryParse(rp, NumberStyles.Integer, CultureInfo.InvariantCulture, out var rpv) ? rpv : 0;
        int interrupted = a.TryGetValue("interrupted", out var ir) && int.TryParse(ir, NumberStyles.Integer, CultureInfo.InvariantCulture, out var irv) ? irv : 0;
        return new RestartNote(a.GetValueOrDefault("at", ""), after, a.GetValueOrDefault("kind", ""), a.GetValueOrDefault("from"), a.GetValueOrDefault("to"), replayed, interrupted);
    }

    // MARK: - Card formatters

    private static TranscriptRow MovedCard(MovedNote m)
    {
        var baseTitle = $"Session moved to {(m.To.Length == 0 ? "another machine" : m.To)}";
        var titleParts = new[] { baseTitle, NonEmpty(m.Os), NonEmpty(m.Cwd) is { } cwd ? TildePath(cwd) : null }.OfType<string>();
        var subParts = new List<string>();
        if (m.From.Length > 0) subParts.Add($"from {m.From}");
        if (m.Clock.Length > 0) subParts.Add(m.Clock.Length <= 5 ? m.Clock : m.Clock[..5]);
        if (m.Runtime == "reset") subParts.Add("Python runtime reset");
        if (m.JobsLeft > 0) subParts.Add($"{m.JobsLeft} {(m.JobsLeft == 1 ? "job" : "jobs")} left on {(m.From.Length == 0 ? "the old machine" : m.From)}");
        if (m.Approvals.Length > 0) subParts.Add($"approvals kept: {(m.Approvals == "ask" ? "Ask" : m.Approvals == "off" ? "Off" : m.Approvals)}");
        if (!m.Messaging) subParts.Add("agent messaging off");
        if (m.Pending) subParts.Add("open turn waits for Resume");
        var body = m.CwdMissing
            ? $"{TildePath(m.CwdWas ?? "the folder")} does not exist on {(m.To.Length == 0 ? "target" : m.To)} \u2014 working in {TildePath(m.Cwd)}"
            : null;
        return new TranscriptRow.Card(TranscriptCardKind.Moved, string.Join(" \u00B7 ", titleParts), NonEmpty(string.Join(" \u00B7 ", subParts)), body);
    }

    private static TranscriptRow RestartCard(RestartNote r)
    {
        bool moved = r.Cause is "transfer" or "takeover";
        var head = moved ? $"Resumed on {r.To ?? "this machine"} after {HumanSecs(r.After)}" : $"Resumed after {HumanSecs(r.After)}";
        string? causeStr = moved
            ? (r.From is { } fr ? $"{(r.Cause == "takeover" ? "taken over" : "moved")} from {fr}" : null)
            : r.Cause switch
            {
                "crash" => "the engine crashed",
                "shutdown" => "the engine shut down",
                "update" => "the engine updated",
                "" => null,
                _ => $"{r.Cause} restart",
            };
        var parts = new List<string> { head };
        if (causeStr is not null) parts.Add(causeStr);
        if (r.Replayed > 0) parts.Add($"{r.Replayed} {(r.Replayed == 1 ? "call" : "calls")} replayed");
        if (r.Interrupted > 0) parts.Add($"{r.Interrupted} {(r.Interrupted == 1 ? "call" : "calls")} interrupted");
        return new TranscriptRow.Card(TranscriptCardKind.EngineRestart, string.Join(" \u00B7 ", parts));
    }

    private static TranscriptRow FileCard(FileNote f, bool ended)
    {
        var subParts = new[]
        {
            NonEmpty(f.State),
            f.Bytes is { } b ? FormatBytes(b) : null,
            NonEmpty(f.From) is { } fr ? $"from {fr}" : null,
            ended ? "not given to agent" : null,
        }.OfType<string>();
        return new TranscriptRow.Card(TranscriptCardKind.File, f.Name, NonEmpty(string.Join(" \u00B7 ", subParts)), f.Reason is { } rs ? NonEmpty(rs) : null);
    }

    // MARK: - User-bubble prefix parsers

    private static (string Label, string Body)? ParseMeetingLine(string text)
    {
        if (ReMeetingDismissed.Match(text) is { Success: true } dm)
            return ($"dismissed \u201C{dm.Groups[1].Value}\u201D", "");
        if (ReMeetingNudge.Match(text) is { Success: true } nm)
            return ("reminder: brief it", nm.Groups[1].Value);
        var hm = ReMeetingHead.Match(text);
        if (!hm.Success) return null;
        var head = hm.Groups[1].Value;
        var body = text[hm.Length..];
        if (ReMeetingStamp.IsMatch(head))
        {
            if (body.StartsWith("started.", StringComparison.Ordinal))
                return ("meeting started", Trim(body["started.".Length..]));
            return ($"transcript {head}", body);
        }
        if (ReMeetingRequest.Match(head) is { Success: true } rm) return ($"request \u00B7 {rm.Groups[1].Value}", body);
        if (ReMeetingTapped.Match(head) is { Success: true } tm) return ($"tapped \u201C{tm.Groups[1].Value}\u201D", body);
        if (ReMeetingDeeper.Match(head) is { Success: true } dpm) return ($"deeper on \u201C{dpm.Groups[1].Value}\u201D", body);
        if (head == "summary") return ("summary requested", body);
        return null;
    }

    private static (string Id, int Count, string Text)? ParseBroadcast(string text)
    {
        var s = TrimStart(text);
        var m = ReBroadcast.Match(s);
        if (!m.Success || !int.TryParse(m.Groups[2].Value, NumberStyles.Integer, CultureInfo.InvariantCulture, out var count)) return null;
        return (m.Groups[1].Value, count, s[m.Length..]);
    }

    private static (string Name, string Version, string? Action, string Message)? ParseAppInput(string text)
    {
        var m = ReAppHead.Match(text);
        if (!m.Success) return null;
        var action = GroupOrNull(m, 4);
        var rest = text[m.Length..];
        if (ReAppForm.Match(rest) is { Success: true } fm) rest = rest[..fm.Index];
        int ctxIdx = rest.IndexOf("\n\ncontext:\n", StringComparison.Ordinal);
        if (ctxIdx >= 0) rest = rest[..ctxIdx];
        return (m.Groups[1].Value, m.Groups[2].Value, action, rest);
    }

    private static HistoryChannel? OriginOf(string text, HistoryChannel? channel)
    {
        if (channel is not null) return channel;
        if (ReSlackMarker.Match(text) is { Success: true } m)
            return new HistoryChannel { Via = "slack", Chat = m.Groups[1].Value == "dm" ? "dm" : "group" };
        return null;
    }

    private static string ShownText(string text, HistoryChannel? channel)
    {
        var s = text;
        if (ReSlackMarker.Match(s) is { Success: true } m) s = s[m.Length..];
        if (!string.IsNullOrEmpty(channel?.From) && s.StartsWith($"{channel!.From}: ", StringComparison.Ordinal))
            s = s[(channel.From!.Length + 2)..];
        return s;
    }

    private static string OriginLabel(HistoryChannel o)
    {
        var whereStr = o.Via switch
        {
            "slack" => o.Chat == "dm" ? "Slack \u00B7 DM" : !string.IsNullOrEmpty(o.Title) ? $"Slack \u00B7 #{o.Title}" : "Slack \u00B7 channel",
            "signal" => "Signal",
            "whatsapp" => o.Chat == "group" ? $"WhatsApp \u00B7 {(!string.IsNullOrEmpty(o.Title) ? o.Title : "group")}" : "WhatsApp",
            "telegram" => o.Chat == "dm" ? "Telegram \u00B7 DM" : $"Telegram \u00B7 {(!string.IsNullOrEmpty(o.Title) ? o.Title : "group")}",
            _ => Capitalize(o.Via),
        };
        return !string.IsNullOrEmpty(o.From) ? $"{whereStr} \u00B7 from {o.From}" : whereStr;
    }

    private sealed record AttachRef(string Kind, string Id, string Title, string Meta);

    private static (List<AttachRef> Refs, string Body) ParseAttachments(string text)
    {
        var lines = text.Split('\n');
        var refs = new List<AttachRef>();
        int i = 0;
        while (i < lines.Length)
        {
            var line = lines[i];
            if (ReAttached.Match(line) is { Success: true } m)
            {
                refs.Add(new AttachRef(m.Groups[1].Value, m.Groups[2].Value, UnescapeBackslash(m.Groups[3].Value), GroupOrNull(m, 4) ?? ""));
                i++;
            }
            else if (ReLegacyDoc.Match(line) is { Success: true } lm)
            {
                var id = lm.Groups[1].Value;
                bool isKnowledge = id.StartsWith("knowledge:", StringComparison.Ordinal);
                refs.Add(new AttachRef(isKnowledge ? "knowledge" : "note", isKnowledge ? id["knowledge:".Length..] : id, UnescapeBackslash(lm.Groups[2].Value), ""));
                i++;
            }
            else break;
        }
        return (refs, string.Join("\n", lines[i..]));
    }

    private static (int Secs, string Body)? ParseVoiceNote(string text)
    {
        var m = ReVoiceNote.Match(text);
        if (!m.Success || !int.TryParse(m.Groups[1].Value, NumberStyles.Integer, CultureInfo.InvariantCulture, out var secs)) return null;
        return (secs, text[m.Length..]);
    }

    private static (int Secs, bool Interrupted, string Text)? ParseSpoken(string text)
    {
        var s = TrimStart(text);
        var m = ReSpoken.Match(s);
        if (!m.Success || !int.TryParse(m.Groups[1].Value, NumberStyles.Integer, CultureInfo.InvariantCulture, out var secs)) return null;
        return (secs, m.Groups[2].Success, s[m.Length..]);
    }

    private static (int? Secs, string Body)? ParseCommand(string text)
    {
        var m = ReCommand.Match(text);
        if (!m.Success) return null;
        int? secs = m.Groups[1].Success && int.TryParse(m.Groups[1].Value, NumberStyles.Integer, CultureInfo.InvariantCulture, out var sv) ? sv : null;
        return (secs, text[m.Length..]);
    }

    private sealed record BoardRef(string Doc, string? Block, string? At);
    private sealed record BoardAsk(BoardRef Ref, string? Quote, string Question);

    private static BoardAsk? ParseBoardAsk(string body)
    {
        var lines = body.Split('\n');
        if (lines.Length == 0 || ParseBoardHeader(lines[0]) is not { } r) return null;
        var quote = new List<string>();
        int i = 1;
        while (i < lines.Length && lines[i].StartsWith("> ", StringComparison.Ordinal))
        {
            quote.Add(lines[i][2..]);
            i++;
        }
        var question = Trim(string.Join("\n", lines[i..]));
        return new BoardAsk(r, quote.Count == 0 ? null : string.Join("\n", quote), question);
    }

    private static BoardRef? ParseBoardHeader(string line)
    {
        var m = ReBoardHead.Match(line);
        if (!m.Success) return null;
        var doc = m.Groups[1].Value;
        string? block = null, at = null;
        var tail = GroupOrNull(m, 2) ?? "";
        foreach (var part in tail.Split(" \u00B7 "))
        {
            if (part.Length == 0) continue;
            if (ReBoardBlock.Match(part) is { Success: true } bm)
            {
                if (block is not null) return null;
                block = bm.Groups[1].Value;
                continue;
            }
            if (ParseBoardAt(part) is not { } parsedAt || at is not null) return null;
            at = parsedAt;
        }
        return new BoardRef(doc, block, at);
    }

    private static string? ParseBoardAt(string field)
    {
        if (ReBoardWord.Match(field) is { Success: true } wm)
        {
            var kind = wm.Groups[1].Value;
            var val = wm.Groups[2].Value;
            if (kind == "node") return $"node {val}";
            if (!int.TryParse(val, NumberStyles.Integer, CultureInfo.InvariantCulture, out var n) || n < 0) return null;
            return $"{kind} {n}";
        }
        if (field.Contains("..", StringComparison.Ordinal)) return null;
        if (ReBoardPath.Match(field) is { Success: true } pm)
        {
            var path = pm.Groups[1].Value;
            var a = pm.Groups[2].Value;
            if (pm.Groups[3].Success && pm.Groups[3].Value != a) return $"{path}:{a}-{pm.Groups[3].Value}";
            return $"{path}:{a}";
        }
        if (!field.Any(char.IsWhiteSpace) && field is not ("block" or "node" or "step" or "stale")) return field;
        return null;
    }

    private static string FormatBoardPlace(BoardRef r)
    {
        var joined = string.Join(" \u00B7 ", new[] { r.At, r.Block is { } b ? $"block {b}" : null }.OfType<string>());
        return joined.Length == 0 ? r.Doc : joined;
    }

    // MARK: - Screen lines & binary tokens

    private sealed record ScreenChipInfo(string Label, string? Detail);
    private sealed record BinaryToken(bool IsDocument, string Name);

    private static (string Body, List<ScreenChipInfo> Screens, List<BinaryToken> Tokens) ParseScreenLines(string text)
    {
        var tokens = new List<BinaryToken>();
        var stripped = ReBinaryToken.Replace(text, m =>
        {
            tokens.Add(new BinaryToken(m.Groups[1].Value == "document", m.Groups[2].Value));
            return "";
        });

        var screens = new List<ScreenChipInfo>();
        var bodyLines = new List<string>();
        foreach (var line in stripped.Split('\n'))
        {
            if (ParseScreenLine(line) is { } sc) screens.Add(sc);
            else bodyLines.Add(line);
        }
        return (Trim(string.Join("\n", bodyLines)), screens, tokens);
    }

    private static ScreenChipInfo? ParseScreenLine(string line)
    {
        if (line.StartsWith("[screen] ", StringComparison.Ordinal))
        {
            var rest = Trim(line["[screen] ".Length..]);
            if (rest.Length > 0)
            {
                var clipped = rest.Length > 48 ? rest[..47] + "\u2026" : rest;
                return new ScreenChipInfo("Screen", clipped);
            }
        }
        var m = ReScreenHead.Match(line);
        if (!m.Success) return null;
        if (GroupOrNull(m, 6) is { Length: > 0 } gesturesStr)
        {
            foreach (var g in SplitGestures(gesturesStr))
                if (!IsValidGesture(g)) return null;
        }
        var app = GroupOrNull(m, 3) is { } a ? UnescapeBackslash(a) : null;
        var title = GroupOrNull(m, 4) is { } t ? UnescapeBackslash(t) : null;
        var label = app ?? title ?? $"Screen {m.Groups[1].Value}/{m.Groups[2].Value}";
        var detail = app is not null ? title : null;
        return new ScreenChipInfo(label, detail);
    }

    private static List<string> SplitGestures(string s)
    {
        var outList = new List<string>();
        var cur = new StringBuilder();
        bool quoted = false;
        int i = 0;
        while (i < s.Length)
        {
            char c = s[i];
            if (c == '\\' && quoted)
            {
                cur.Append(c);
                i++;
                if (i < s.Length) { cur.Append(s[i]); i++; }
                continue;
            }
            if (c == '"') { quoted = !quoted; cur.Append(c); i++; continue; }
            if (!quoted && c == ';' && i + 1 < s.Length && s[i + 1] == ' ')
            {
                outList.Add(cur.ToString());
                cur.Clear();
                i += 2;
                continue;
            }
            cur.Append(c);
            i++;
        }
        outList.Add(cur.ToString());
        return outList;
    }

    private static bool IsValidGesture(string s) =>
        ReGestureCircled.IsMatch(s) || ReGestureUnderlined.IsMatch(s) || ReGestureRested.IsMatch(s) || ReGestureEndedAt.IsMatch(s) || s.StartsWith("ended on ", StringComparison.Ordinal);

    // MARK: - Slack shared messages

    private sealed record SharedMessage(bool Forwarded, string Author, string? Channel, string? Time, string Body, string? Files);
    private abstract record SlackSegment;
    private sealed record TextSegment(string Text) : SlackSegment;
    private sealed record SharedSegment(SharedMessage Message) : SlackSegment;
    private sealed record AttachmentSegment(string? From, string Text) : SlackSegment;

    private static bool ContainsSharedHeader(string text) => text.Split('\n').Any(l => ParseSharedHeader(l) is not null);

    private static (bool Forwarded, string Author, string? Channel, string? Time)? ParseSharedHeader(string line)
    {
        var m = ReSharedHead.Match(line);
        if (!m.Success) return null;
        var parts = m.Groups[2].Value.Split(" \u00B7 ");
        if (parts.Length == 0 || parts[0].Length == 0) return null;
        string? channel = null, time = null;
        int at = 0;
        for (int i = 1; i < parts.Length; i++)
        {
            var part = parts[i];
            if (at < 1 && part.StartsWith("#", StringComparison.Ordinal) && part.Length > 1) { channel = part[1..]; at = 1; }
            else if (at < 2 && ReSharedTime.IsMatch(part)) { time = part; at = 2; }
            else if (at < 3 && ReSharedUrl.IsMatch(part)) { at = 3; }
            else return null;
        }
        return (m.Groups[1].Value == "forwarded", parts[0], channel, time);
    }

    private static List<SlackSegment> ParseShared(string text, bool allowAttachment)
    {
        var lines = text.Split('\n');
        var outList = new List<SlackSegment>();
        var plain = new List<string>();
        void Flush()
        {
            if (plain.Count > 0) { outList.Add(new TextSegment(string.Join("\n", plain))); plain.Clear(); }
        }
        int i = 0;
        while (i < lines.Length)
        {
            var line = lines[i];
            if (ParseSharedHeader(line) is { } head)
            {
                int j = i + 1;
                var quoted = new List<string>();
                while (j < lines.Length && ReSharedQuote.IsMatch(lines[j]))
                {
                    var q = lines[j];
                    quoted.Add(q.Length >= 2 ? q[2..] : "");
                    j++;
                }
                string? files = null;
                if (j < lines.Length && ReSharedFiles.Match(lines[j]) is { Success: true } fm) { files = fm.Groups[1].Value; j++; }
                if (j < lines.Length && ReSharedSource.IsMatch(lines[j])) j++;
                Flush();
                outList.Add(new SharedSegment(new SharedMessage(head.Forwarded, head.Author, head.Channel, head.Time, string.Join("\n", quoted), files)));
                i = j;
                continue;
            }
            if (allowAttachment && ReSharedAttachment.Match(line) is { Success: true } am)
            {
                Flush();
                outList.Add(new AttachmentSegment(GroupOrNull(am, 1), GroupOrNull(am, 2) ?? ""));
                i++;
                continue;
            }
            plain.Add(line);
            i++;
        }
        Flush();
        return outList;
    }

    private static string CleanMrkdwn(string text) => ReMrkdwn.Replace(text, m =>
    {
        if (m.Groups[4].Success)
        {
            var url = m.Groups[4].Value;
            var label = m.Groups[5].Success ? m.Groups[5].Value : "";
            return label.Length == 0 ? url : label;
        }
        var sigil = m.Groups[1].Value;
        var id = m.Groups[2].Value;
        var name = m.Groups[3].Success ? m.Groups[3].Value : "";
        return $"{sigil}{(name.Length == 0 ? id : name)}";
    });

    // MARK: - Helpers

    private static string StripVisionEnvelope(string text)
    {
        var s = Trim(text);
        const string open = "<vision_observation>", close = "</vision_observation>";
        if (s.StartsWith(open, StringComparison.Ordinal)) s = TrimStart(s[open.Length..]);
        if (s.EndsWith(close, StringComparison.Ordinal)) s = TrimEnd(s[..^close.Length]);
        return s;
    }

    private static string? Attr(string open, string key)
    {
        int idx = open.IndexOf(key, StringComparison.Ordinal);
        if (idx < 0) return null;
        var tail = open[(idx + key.Length)..];
        int quote = tail.IndexOf('"');
        return quote >= 0 ? tail[..quote] : tail;
    }

    private static Dictionary<string, string> TagAttrs(string tag)
    {
        var outMap = new Dictionary<string, string>(StringComparer.Ordinal);
        foreach (Match m in ReTagAttr.Matches(tag))
            outMap[m.Groups[1].Value] = UnescapeXml(m.Groups[2].Value);
        return outMap;
    }

    private static string UnescapeXml(string s) => s
        .Replace("&quot;", "\"")
        .Replace("&apos;", "'")
        .Replace("&lt;", "<")
        .Replace("&gt;", ">")
        .Replace("&amp;", "&");

    private static string UnescapeBackslash(string s)
    {
        var sb = new StringBuilder(s.Length);
        for (int i = 0; i < s.Length; i++)
        {
            if (s[i] == '\\' && i + 1 < s.Length) sb.Append(s[++i]);
            else sb.Append(s[i]);
        }
        return sb.ToString();
    }

    private static string InnerTag(string s, string tag)
    {
        var open = $"<{tag}>";
        var close = $"</{tag}>";
        int a = s.IndexOf(open, StringComparison.Ordinal);
        if (a < 0) return "";
        int b = s.IndexOf(close, a + open.Length, StringComparison.Ordinal);
        return b < 0 ? "" : Trim(s[(a + open.Length)..b]);
    }

    private static string HumanSecs(string raw) => int.TryParse(raw, NumberStyles.Integer, CultureInfo.InvariantCulture, out var s) ? HumanSecs(s) : raw;

    private static string HumanSecs(int s)
    {
        int h = s / 3600;
        int m = (s % 3600) / 60;
        if (h > 0) return m > 0 ? $"{h} h {m} min" : $"{h} h";
        return m > 0 ? $"{m} min" : $"{s} s";
    }

    private static string Hhmm(string iso) => ReHhmm.Match(iso) is { Success: true } m ? m.Groups[1].Value : iso;

    private static string ChildWord(string word) => word switch
    {
        "no_first_update" => "no first update",
        "silent" => "gone quiet",
        "not_running" => "not running",
        _ => word.Replace('_', ' '),
    };

    private static string CapWords(string cap) => cap switch
    {
        "read_only" => "read only",
        "mutating" => "can change things",
        _ => cap.Replace('_', ' '),
    };

    private static string TildePath(string path) => ReHomeDir.Match(path) is { Success: true } m ? "~" + path[m.Length..] : path;

    private static string FormatBytes(int bytes)
    {
        if (bytes < 1024) return $"{bytes} B";
        double kb = bytes / 1024.0;
        if (bytes < 1024 * 1024) return FormatSize(kb, "KB");
        double mb = kb / 1024.0;
        if (bytes < 1024 * 1024 * 1024) return FormatSize(mb, "MB");
        return FormatSize(mb / 1024.0, "GB");
    }

    private static string FormatSize(double v, string unit)
    {
        if (v < 10)
        {
            var s = v.ToString("0.0", CultureInfo.InvariantCulture);
            return $"{(s.EndsWith(".0", StringComparison.Ordinal) ? s[..^2] : s)} {unit}";
        }
        return $"{(int)Math.Round(v, MidpointRounding.AwayFromZero)} {unit}";
    }

    private static string? WorstSeverity(IEnumerable<string> severities)
    {
        static int Rank(string s) => s switch { "advice" => 0, "nit" => 1, "concern" => 2, "blocker" => 3, _ => -1 };
        string? worst = null;
        int bestRank = int.MinValue;
        foreach (var s in severities)
        {
            int r = Rank(s);
            if (worst is null || r > bestRank) { worst = s; bestRank = r; }
        }
        return worst;
    }

    private static string Capitalize(string s) => s.Length == 0 ? s : char.ToUpperInvariant(s[0]) + s[1..];
    private static string? NonEmpty(string s) => s.Length == 0 ? null : s;
    private static string Trim(string s) => s.Trim();
    private static string TrimStart(string s) => s.TrimStart();
    private static string TrimEnd(string s) => s.TrimEnd();
    private static string? GroupOrNull(Match m, int idx) => m.Groups.Count > idx && m.Groups[idx].Success ? m.Groups[idx].Value : null;

    // MARK: - Compiled regexes

    private static Regex Rx(string pattern, RegexOptions opts = RegexOptions.None) => new(pattern, opts | RegexOptions.Compiled | RegexOptions.CultureInvariant);

    private static readonly Regex ReSelfClosing = Rx($"^<({string.Join("|", SelfClosingTags.OrderBy(t => t, StringComparer.Ordinal))}) ");
    private static readonly Regex ReTagAttr = Rx(@"([a-z0-9_]+)=""([^""]*)""");
    private static readonly Regex ReFileHint = Rx(@"^(?:Files from [^\n]* are arriving; a notice follows when each one is saved or fails\.|File notice from theuth[,:][^\n]*)(?:\n|$)");
    private static readonly Regex ReFileEnded = Rx(@"^File notice from theuth: the share with [^\n]* has ended, so this was not given to the agent\.");
    private static readonly Regex ReInboxNote = Rx(@"^Messages in this session come from [^\n]*(?:\n|$)");
    private static readonly Regex ReMessageNote = Rx(@"^This message comes from [^\n]*(?:\n|$)");

    public const string WakePattern = @"^Wake: (?:task (\S+)(?: — (.*?))?|no task)\. Reason: ([a-z_]+)\.(?: \(Raised (\d+) times\.\))? Do not switch to another task until this wake is handled\.(?:\n\n<task ([^\n]*?)>\n([\s\S]*?)\n<\/task>)?(?:\n\n<roster>\n([\s\S]*?)\n<\/roster>)?(?:\n\n<comments>\n([\s\S]*?)\n<\/comments>)?(?:\n\n<anomaly>\n([\s\S]*?)\n<\/anomaly>)?$";
    private static readonly Regex ReWake = Rx(WakePattern);
    private static readonly Regex ReAnomalyAgent = Rx(@"^Team health anomaly for agent `([^`\n]+)`:$", RegexOptions.Multiline);
    private static readonly Regex ReAnomalyRule = Rx(@"^[a-z_]+$");
    private static readonly Regex ReAnomalyValueThreshold = Rx(@"^(\d+) \(threshold: (\d+)\)$");
    private static readonly Regex ReAnomalyDigits = Rx(@"^\d+$");
    private static readonly Regex ReResumeRestored = Rx(@"^The theuth engine restarted at (\d{2}:\d{2}:\d{2})(?: while you were working on: ""([\s\S]*?)"")?\. Your session with this harness has been restored");
    private static readonly Regex ReResumeFresh = Rx(@"^The theuth engine restarted at (\d{2}:\d{2}:\d{2}) and your previous harness session(?: (\S+))? could not be loaded,[^\n]*\n");
    private static readonly Regex ReParentViewLine = Rx(@"^(\d+)\+(\d+)\|[\s\S]*$");
    private static readonly Regex ReHhmm = Rx(@"T(\d{2}:\d{2})");
    private static readonly Regex ReHomeDir = Rx(@"^/(?:home|Users)/[^/]+(?=/|$)");
    private static readonly Regex ReSiblingNote = Rx(@"^<sibling (s\d+)> ([^\r\n]+)$");
    private static readonly Regex ReStreamDone = Rx(@"^<stream (s\d+) done> ([^\r\n]+)$");

    private static readonly Regex ReMeetingDismissed = Rx(@"^\[meeting: user dismissed ""([^""]*)"" — not useful\]$");
    private static readonly Regex ReMeetingNudge = Rx(@"^\[meeting: no brief was produced for ([\s\S]*?) — ");
    private static readonly Regex ReMeetingHead = Rx(@"^\[meeting ([^\]]*)\]\s?");
    private static readonly Regex ReMeetingStamp = Rx(@"^(\d\d:\d\d:\d\d)$");
    private static readonly Regex ReMeetingRequest = Rx(@"^request, (typed|spoken)$");
    private static readonly Regex ReMeetingTapped = Rx(@"^tapped ""([^""]*)""$");
    private static readonly Regex ReMeetingDeeper = Rx(@"^deeper on ""([^""]*)""");

    private static readonly Regex ReBroadcast = Rx(@"^\[broadcast ([0-9a-f]{4}) · (\d+) sessions\](?:\n|$)");
    private static readonly Regex ReAppHead = Rx(@"^\[app (.+?) v(\d+) · ([^\]]+?)(?: · action (\S+))?\]\n");
    private static readonly Regex ReAppForm = Rx(@"\n\nform(?: ([^\n:]+))?:\n");
    private static readonly Regex ReSlackMarker = Rx(@"^\[slack (dm|channel)\](?:\n|$)");
    private static readonly Regex ReAttached = Rx(@"^\[attached (note|knowledge|artifact|session|meeting|notebook|source|whiteboard|file|terminal) (\S+) ""((?:[^""\\]|\\.)*)""(?: · ([^\]]*))?\]$");
    private static readonly Regex ReLegacyDoc = Rx(@"^\[doc (\S+) ""((?:[^""\\]|\\.)*)""\]$");
    private static readonly Regex ReVoiceNote = Rx(@"^\s*\[voice note, (\d+) s\]\s*");
    private static readonly Regex ReSpoken = Rx(@"^\[spoken, (\d+) s(, interrupted)?\]\s*");
    private static readonly Regex ReCommand = Rx(@"^\s*\[command(?:, (\d+) s)?\]\s*");

    private static readonly Regex ReBoardHead = Rx(@"^\[board (\S+)((?: · [^\]]+)*)\]$");
    private static readonly Regex ReBoardBlock = Rx(@"^block (\S+)$");
    private static readonly Regex ReBoardWord = Rx(@"^(node|step|stale) (.+)$");
    private static readonly Regex ReBoardPath = Rx(@"^(.+?):(\d+)(?:-(\d+))?$");

    private static readonly Regex ReBinaryToken = Rx(@" ?\[(image|document): ([^\]\n]+)\]");
    private static readonly Regex ReScreenHead = Rx(@"^\[screen (\d+)/(\d+)(?: ""((?:\\.|[^\\])*?)""(?= · ))?(?: · ""((?:\\.|[^\\])*?)""(?= · ))?(?: · (\S+?)(?= · ))?(?: · pointer: (.*?))? · accessibility: (on|off)\]$");
    private static readonly Regex ReGestureCircled = Rx(@"^circled \((-?\d+),(-?\d+)\)–\((-?\d+),(-?\d+)\)(?:: (.*))?$");
    private static readonly Regex ReGestureUnderlined = Rx(@"^underlined \((-?\d+),(-?\d+)\)→\((-?\d+),(-?\d+)\)(?:: (.*))?$");
    private static readonly Regex ReGestureRested = Rx(@"^rested on \((-?\d+),(-?\d+)\) for (\d+) ms(?:: (.*))?$");
    private static readonly Regex ReGestureEndedAt = Rx(@"^ended on \((-?\d+),(-?\d+)\)$");

    private static readonly Regex ReSharedHead = Rx(@"^\[(forwarded|linked) message from (.+)\]$");
    private static readonly Regex ReSharedTime = Rx(@"^\d{4}-\d{2}-\d{2} \d{2}:\d{2} UTC$");
    private static readonly Regex ReSharedUrl = Rx(@"^https?://\S+$");
    private static readonly Regex ReSharedQuote = Rx(@"^>(?: |$)");
    private static readonly Regex ReSharedFiles = Rx(@"^\(files: (.+)\)$");
    private static readonly Regex ReSharedSource = Rx(@"^\((?:channel|ts|thread_ts) [^\s,)]+(?:, (?:ts|thread_ts) [^\s,)]+)*\)$");
    private static readonly Regex ReSharedAttachment = Rx(@"^\[attachment(?: from ([^\]]+))?\](?: (.*))?$");
    private static readonly Regex ReMrkdwn = Rx(@"<([#@])([A-Z0-9]+)(?:\|([^>]*))?>|<(https?://[^|>\s]+)(?:\|([^>]*))?>");
}
