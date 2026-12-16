using System.Globalization;
using System.Text.Json;
using System.Text.RegularExpressions;
using Theuth.Companion.Rpc;

namespace Theuth.Companion.Core;

/// <summary>Participant status mapped to ICS words (<c>EventKitMapping.swift:58-64</c>).</summary>
public enum CalendarResponseStatus
{
    Unknown,
    Accepted,
    Tentative,
    Declined,
    Pending,
}

/// <summary>One attendee or organizer read from the OS calendar store, plain-value for unit tests.</summary>
public sealed record CalendarPerson(
    string? Name,
    string? Email,
    CalendarResponseStatus Status = CalendarResponseStatus.Unknown,
    bool IsMe = false)
{
    /// <summary>158 §8.3: name, else the email's local part; status as ICS words.</summary>
    public Attendee ToAttendee()
    {
        string? mail = Email?.Trim();
        if (mail is { Length: > 0 } && mail.StartsWith("mailto:", StringComparison.OrdinalIgnoreCase))
            mail = mail[7..];
        if (string.IsNullOrWhiteSpace(mail)) mail = null;

        string name = !string.IsNullOrWhiteSpace(Name)
            ? Name.Trim()
            : mail is not null
                ? (mail.IndexOf('@') is int at && at > 0 ? mail[..at] : mail)
                : "";

        string? status = Status switch
        {
            CalendarResponseStatus.Accepted => "ACCEPTED",
            CalendarResponseStatus.Tentative => "TENTATIVE",
            CalendarResponseStatus.Declined => "DECLINED",
            CalendarResponseStatus.Pending => "NEEDS-ACTION",
            _ => null,
        };
        return new Attendee { Name = name, Email = mail, Status = status, IsMe = IsMe };
    }
}

/// <summary>
/// Plain-value mirror of one calendar appointment (port of macOS <c>EventFields</c>, <c>EventKitMapping.swift:7-47</c>),
/// testable without WinRT's <c>AppointmentStore</c>.
/// </summary>
public sealed record CalendarEventFields(
    string Uid,
    string? Title,
    DateTimeOffset Start,
    DateTimeOffset End,
    bool IsAllDay = false,
    string? Tz = null,
    string? Location = null,
    string? Notes = null,
    Uri? Url = null,
    CalendarPerson? Organizer = null,
    IReadOnlyList<CalendarPerson>? Attendees = null,
    DateTimeOffset? Occurrence = null,
    bool Cancelled = false);

/// <summary>
/// 158 §7.3 join-link extraction (port of macOS <c>JoinLink</c>, <c>EventKitMapping.swift:95-125</c>): event URI first,
/// then the first URL in <c>location</c> / <c>notes</c> whose host matches a meeting service; Google redirect wrappers
/// (<c>https://www.google.com/url?q=…</c>) are unwrapped.
/// </summary>
public static partial class CalendarJoinLink
{
    public static readonly IReadOnlyList<string> Hosts = new[]
    {
        "zoom.us", ".zoom.us", "meet.google.com", "teams.microsoft.com", "teams.live.com", ".webex.com", "facetime.apple.com",
    };

    [GeneratedRegex(@"(?:https?://[^\s<>""'()\[\]]+|\b(?:[a-z0-9-]+\.)?(?:zoom\.us|meet\.google\.com|teams\.microsoft\.com|teams\.live\.com|webex\.com|facetime\.apple\.com)/[^\s<>""'()\[\]]*)", RegexOptions.IgnoreCase | RegexOptions.CultureInvariant)]
    private static partial Regex UrlPattern();

    public static Uri? Find(Uri? url, string? location, string? notes)
    {
        if (url is not null)
        {
            var u = Unwrap(url);
            if (IsMeeting(u)) return u;
        }
        foreach (var text in new[] { location, notes })
        {
            if (string.IsNullOrWhiteSpace(text)) continue;
            foreach (var candidate in Urls(text))
            {
                var u = Unwrap(candidate);
                if (IsMeeting(u)) return u;
            }
        }
        return null;
    }

    public static bool IsMeeting(Uri u)
    {
        var host = u.Host.ToLowerInvariant();
        if (host.Length == 0) return false;
        foreach (var h in Hosts)
        {
            if (h[0] == '.' ? host.EndsWith(h, StringComparison.Ordinal) : host == h) return true;
        }
        return false;
    }

    /// <summary><c>https://www.google.com/url?q=&lt;target&gt;&amp;…</c> → <c>&lt;target&gt;</c>.</summary>
    public static Uri Unwrap(Uri u)
    {
        var host = u.Host.ToLowerInvariant();
        if ((host == "www.google.com" || host == "google.com") && u.AbsolutePath == "/url")
        {
            var query = u.Query.TrimStart('?');
            foreach (var pair in query.Split('&', StringSplitOptions.RemoveEmptyEntries))
            {
                int eq = pair.IndexOf('=');
                if (eq > 0 && pair[..eq] == "q")
                {
                    var decoded = Uri.UnescapeDataString(pair[(eq + 1)..].Replace('+', ' '));
                    if (Uri.TryCreate(decoded, UriKind.Absolute, out var target)) return target;
                }
            }
        }
        return u;
    }

    public static IReadOnlyList<Uri> Urls(string text)
    {
        var result = new List<Uri>();
        foreach (Match m in UrlPattern().Matches(text))
        {
            var raw = m.Value.TrimEnd('.', ',', ';', ':', '!', '?');
            if (!raw.StartsWith("http://", StringComparison.OrdinalIgnoreCase)
                && !raw.StartsWith("https://", StringComparison.OrdinalIgnoreCase))
            {
                raw = "https://" + raw;
            }
            if (Uri.TryCreate(raw, UriKind.Absolute, out var uri)) result.Add(uri);
        }
        return result;
    }
}

/// <summary>158 §7.2 / §7.4 mapping and window policy for the companion calendar source (mirrors <c>EventKitSource.swift</c> + <c>EventKitMapping.swift</c>).</summary>
public static class CalendarMapping
{
    /// <summary>Engine source id accepted by <c>calendar_push</c> and <c>calendar_source_state</c> (<c>crates/meeting/src/calendar/mod.rs:632</c>).</summary>
    public const string SourceId = "eventkit";

    /// <summary>158 §7.2 rolling window: −1 day … +14 days.</summary>
    public static readonly TimeSpan WindowBack = TimeSpan.FromDays(1);
    public static readonly TimeSpan WindowForward = TimeSpan.FromDays(14);

    /// <summary>158 §7.2 change debounce (2 s) and periodic refresh (15 min).</summary>
    public static readonly TimeSpan DebounceDelay = TimeSpan.FromSeconds(2);
    public static readonly TimeSpan RefreshInterval = TimeSpan.FromMinutes(15);

    /// <summary>RFC 3339 UTC whole seconds (<c>2026-10-10T09:00:00Z</c>), matching <c>CalEvent.rfc3339</c>.</summary>
    public static string Rfc3339(DateTimeOffset dt) =>
        dt.ToUniversalTime().ToString("yyyy-MM-dd'T'HH:mm:ss'Z'", CultureInfo.InvariantCulture);

    public static (DateTimeOffset Start, DateTimeOffset End) Window(DateTimeOffset now) =>
        (now - WindowBack, now + WindowForward);

    public static CalEvent ToCalEvent(CalendarEventFields f)
    {
        string? recurrence = f.Occurrence is { } occ ? Rfc3339(occ) : null;
        var join = CalendarJoinLink.Find(f.Url, f.Location, f.Notes);
        var attendees = new ValueList<Attendee>();
        if (f.Attendees is not null)
        {
            foreach (var p in f.Attendees) attendees.Add(p.ToAttendee());
        }
        return new CalEvent
        {
            Id = $"{SourceId}:{f.Uid}:{recurrence ?? ""}",
            Source = SourceId,
            Uid = f.Uid,
            Title = f.Title ?? "",
            Start = Rfc3339(f.Start),
            End = Rfc3339(f.End),
            JoinUrl = join?.AbsoluteUri,
            JoinHost = join?.Host,
            Organizer = f.Organizer?.ToAttendee(),
            Attendees = attendees,
            Description = string.IsNullOrEmpty(f.Notes) ? null : f.Notes,
            AllDay = f.IsAllDay,
            Tz = string.IsNullOrWhiteSpace(f.Tz) ? null : f.Tz,
            Cancelled = f.Cancelled,
            Sequence = 0,
            Location = string.IsNullOrEmpty(f.Location) ? null : f.Location,
            RecurrenceId = recurrence,
        };
    }

    /// <summary>Decodes <c>{"type":"EventKit","enabled":true|false}</c> from the stream; null for anything else.</summary>
    public static bool? DecodeEventKitToggle(string type, ReadOnlySpan<byte> utf8)
    {
        if (type != "EventKit") return null;
        try
        {
            using var doc = JsonDocument.Parse(utf8.ToArray());
            if (doc.RootElement.ValueKind == JsonValueKind.Object
                && doc.RootElement.TryGetProperty("enabled", out var en)
                && en.ValueKind is JsonValueKind.True or JsonValueKind.False)
            {
                return en.GetBoolean();
            }
        }
        catch (JsonException) { }
        return null;
    }
}
