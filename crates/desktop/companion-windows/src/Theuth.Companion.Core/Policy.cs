using Theuth.Companion.Rpc;

namespace Theuth.Companion.Core;

// 130 §4.4 / §5.5 + push-only desktop fallback: only attention items carrying an `alert` from the engine
// notify (`needs_you` → Blocking, `finished` → Deferrable). Pure: items in, banners out; the app posts them
// (W3's Notifier: AppNotificationManager, design 134 D8). Times are DateTimeOffset, intervals seconds.

/// <summary>The alert-driven notification classes.</summary>
public enum NotificationClass { Blocking, Deferrable, Never }

/// <summary>Per-class user preference (Settings › Notifications).</summary>
public enum NotifyMode { Immediate, AtBreak, Off }

public static class NotifyModeText
{
    /// <summary>The persisted word (Swift's raw value): <c>immediate</c> · <c>atBreak</c> · <c>off</c>.</summary>
    public static string RawValue(this NotifyMode m) => m switch
    {
        NotifyMode.Immediate => "immediate",
        NotifyMode.AtBreak => "atBreak",
        _ => "off",
    };

    public static NotifyMode? FromRaw(string? raw) => raw switch
    {
        "immediate" => NotifyMode.Immediate,
        "atBreak" => NotifyMode.AtBreak,
        "off" => NotifyMode.Off,
        _ => null,
    };
}

/// <summary>Settings › Notifications. A value type, as in Swift: a policy keeps its own copy.</summary>
public record struct NotificationPrefs()
{
    public NotifyMode Blocking { get; set; } = NotifyMode.Immediate;
    public NotifyMode Deferrable { get; set; } = NotifyMode.AtBreak;

    public readonly NotifyMode ModeFor(NotificationClass c) => c switch
    {
        NotificationClass.Blocking => Blocking,
        NotificationClass.Deferrable => Deferrable,
        _ => NotifyMode.Off,
    };
}

/// <summary>Registered categories (D8).</summary>
public enum BannerCategory { Question, Approval, Review, Finished, Batch }

/// <summary>Active: a normal banner. Passive: quiet, deferrable.</summary>
public enum BannerLevel { Active, Passive }

/// <summary>One notification the app should post (Swift: one <c>UNNotificationRequest</c>; Windows: one <c>AppNotification</c>).</summary>
public sealed record Banner(
    string Id,
    BannerCategory Category,
    string Title,
    string Body,
    string Thread,
    BannerLevel Level,
    bool Sound,
    ValueList<string> ItemIds)
{
    /// <summary><see cref="Thread"/>: the agent, so an agent's banners stack (Windows: <c>SetGroup</c>).
    /// <see cref="ItemIds"/>: the items it covers (one, or the batch); withdrawn when they are all gone.</summary>
    public const string FloodId = "flood";
}

public sealed class PolicyOutput
{
    public List<Banner> Post { get; } = new();
    public List<string> Withdraw { get; } = new();

    public bool IsEmpty => Post.Count == 0 && Withdraw.Count == 0;

    internal void Merge(PolicyOutput o)
    {
        Post.AddRange(o.Post);
        Withdraw.AddRange(o.Withdraw);
    }
}

public sealed class NotificationPolicy
{
    /// <summary>Held deferrables go out at the latest this long after the first one (seconds).</summary>
    public const double Cap = 120;

    /// <summary>Steady state: at most one deferrable banner per window (seconds).</summary>
    public const double Rate = 120;

    /// <summary>More than this many alert-bearing needs-you items → flood mode.</summary>
    public const int FloodThreshold = 10;

    public NotificationPrefs Prefs { get; set; }
    public DateTimeOffset? PausedUntil { get; private set; }

    private bool primed;
    private List<AttentionItem> held = new();
    private DateTimeOffset? holdingSince;
    private bool breakpointPending;
    private DateTimeOffset? lastDeferrableAt;
    private bool flood;
    private int floodShown;
    private int waitingNow;

    /// <summary>Posted banner id → item ids still waiting.</summary>
    private readonly Dictionary<string, HashSet<string>> live = new(StringComparer.Ordinal);

    /// <summary>155 §7.6: item id → the <c>alert.id</c> already bannered (or held); a new episode is a new id.</summary>
    private Dictionary<string, string> alerted = new(StringComparer.Ordinal);

    public NotificationPolicy() : this(new NotificationPrefs()) { }

    public NotificationPolicy(NotificationPrefs prefs) => Prefs = prefs;

    public int HeldCount => held.Count;
    public bool InFlood => flood;

    public bool IsPaused(DateTimeOffset now) => PausedUntil is { } until && now < until;

    // MARK: classification

    /// <summary>
    /// Only attention items carrying an <c>alert</c> notify: <c>needs_you</c> → <see cref="NotificationClass.Blocking"/>,
    /// <c>finished</c> → <see cref="NotificationClass.Deferrable"/>. Items without an <c>alert</c> never notify.
    /// </summary>
    public static NotificationClass ClassOf(AttentionItem item) => item.Alert switch
    {
        null => NotificationClass.Never,
        { Class: AlertClass.NeedsYou } => NotificationClass.Blocking,
        _ => NotificationClass.Deferrable,
    };

    public static BannerCategory CategoryFor(AttentionItem item) => item.Kind.Tag switch
    {
        AttentionKindTag.Ask or AttentionKindTag.Decision => BannerCategory.Question,
        AttentionKindTag.Approval => BannerCategory.Approval,
        AttentionKindTag.Review => BannerCategory.Review,
        AttentionKindTag.Finished => BannerCategory.Finished,
        _ => BannerCategory.Batch,
    };

    // MARK: inputs

    /// <summary>
    /// Items from <c>attention_list</c>; the first call seeds the alerted set without posting (those were waiting before
    /// the companion started) and only takes the flood reading. Only items carrying a non-null <c>alert</c> can notify —
    /// one banner per <c>alert.id</c>.
    /// </summary>
    public PolicyOutput Update(IReadOnlyList<AttentionItem> items, DateTimeOffset now)
    {
        var output = new PolicyOutput();
        var ids = new HashSet<string>(items.Select(i => i.Id), StringComparer.Ordinal);
        var alertedItemIds = new HashSet<string>(items.Where(i => i.Alert is not null).Select(i => i.Id), StringComparer.Ordinal);
        foreach (var (bid, set) in live.ToList())
        {
            if (set.Count == 0) continue;
            var left = new HashSet<string>(set.Where(ids.Contains), StringComparer.Ordinal);
            if (left.Count == 0)
            {
                output.Withdraw.Add(bid);
                live.Remove(bid);
            }
            else
            {
                live[bid] = left;
            }
        }
        held.RemoveAll(i => !alertedItemIds.Contains(i.Id));
        if (held.Count == 0)
        {
            holdingSince = null;
            breakpointPending = false;
        }
        var fresh = items.Where(i => i.Alert is { } a && (!alerted.TryGetValue(i.Id, out var seen) || seen != a.Id)).ToList();
        alerted = alerted.Where(kv => ids.Contains(kv.Key)).ToDictionary(kv => kv.Key, kv => kv.Value, StringComparer.Ordinal);
        foreach (var item in items)
        {
            if (item.Alert is { } a) alerted[item.Id] = a.Id;
        }
        int waiting = items.Count(i => i.Alert?.Class == AlertClass.NeedsYou);
        waitingNow = waiting;

        if (!primed)
        {
            primed = true;
            flood = Prefs.Blocking != NotifyMode.Off && waiting > FloodThreshold;
            floodShown = flood ? waiting : 0;
            return output;
        }
        if (IsPaused(now)) return output;

        if (Prefs.Blocking != NotifyMode.Off && waiting > FloodThreshold)
        {
            if (!flood)
            {
                flood = true;
                held = new();
                holdingSince = null;
                breakpointPending = false;
                output.Post.Add(FloodBanner(waiting));
            }
        }
        else if (flood)
        {
            flood = false;
            floodShown = 0;
            if (live.Remove(Banner.FloodId)) output.Withdraw.Add(Banner.FloodId);
        }

        foreach (var item in fresh)
        {
            var cls = ClassOf(item);
            if (flood) continue;
            switch (Prefs.ModeFor(cls))
            {
                case NotifyMode.Off:
                    continue;
                case NotifyMode.Immediate:
                    output.Post.Add(MakeBanner(item, cls));
                    break;
                case NotifyMode.AtBreak:
                    held.Add(item);
                    holdingSince ??= now;
                    break;
            }
        }
        output.Merge(Release(now, breakpoint: false));
        return output;
    }

    /// <summary>An app switch or a ≥ 20 s typing pause (<see cref="BreakpointDetector"/>).</summary>
    public PolicyOutput Breakpoint(DateTimeOffset now)
    {
        var output = new PolicyOutput();
        if (IsPaused(now)) return output;
        if (flood && Prefs.Blocking != NotifyMode.Off && FloodWaiting is int waiting && waiting != floodShown)
        {
            output.Post.Add(FloodBanner(waiting));
        }
        output.Merge(Release(now, breakpoint: true));
        return output;
    }

    /// <summary>The 1 Hz timer: the 2-minute cap, the rate window, the end of a pause.</summary>
    public PolicyOutput Tick(DateTimeOffset now)
    {
        if (PausedUntil is { } until && now >= until) PausedUntil = null;
        if (IsPaused(now)) return new PolicyOutput();
        return Release(now, breakpoint: false);
    }

    /// <summary>Menu: Pause 1 h / until tomorrow; null resumes. Nothing is posted while paused; the rail is live.</summary>
    public void Pause(DateTimeOffset? until) => PausedUntil = until;

    // MARK: internals

    private int? FloodWaiting => flood ? waitingNow : null;

    private PolicyOutput Release(DateTimeOffset now, bool breakpoint)
    {
        var output = new PolicyOutput();
        if (breakpoint) breakpointPending = true;
        if (held.Count == 0 || holdingSince is not { } since) return output;
        if (!breakpointPending && (now - since).TotalSeconds < Cap) return output;
        // §5.5 last-but-one row: hold even at a breakpoint until the rate window passes.
        if (lastDeferrableAt is { } last && (now - last).TotalSeconds < Rate) return output;
        var b = held.Count == 1 ? MakeBanner(held[0], ClassOf(held[0])) : BatchBanner(held, now);
        output.Post.Add(b);
        held = new();
        holdingSince = null;
        breakpointPending = false;
        lastDeferrableAt = now;
        return output;
    }

    private Banner MakeBanner(AttentionItem item, NotificationClass cls)
    {
        var who = item.Agent ?? Card.ShortSession(item.Session) ?? "theuth";
        var level = cls == NotificationClass.Deferrable ? BannerLevel.Passive : BannerLevel.Active;
        // 155 §7.6: one banner per `alert.id`, the engine's `why` as the body.
        var b = new Banner(item.Alert?.Id ?? item.Id, CategoryFor(item), $"{who} · {Label(item)}",
            item.Alert?.Why ?? item.Title, who, level, false, ValueList.Of(item.Id));
        live[b.Id] = new HashSet<string>(StringComparer.Ordinal) { item.Id };
        return b;
    }

    private Banner BatchBanner(List<AttentionItem> items, DateTimeOffset now)
    {
        int finished = items.Count(i => i.Alert?.Class == AlertClass.Finished);
        int later = items.Count - finished;
        var parts = new List<string>();
        if (later > 0) parts.Add($"{later} for later");
        if (finished > 0) parts.Add($"{finished} finished");
        var b = new Banner($"batch-{(ulong)now.ToUnixTimeMilliseconds()}", BannerCategory.Batch, "theuth at your break",
            string.Join(" · ", parts), "theuth", BannerLevel.Passive, false, items.Select(i => i.Id).ToValueList());
        live[b.Id] = new HashSet<string>(b.ItemIds, StringComparer.Ordinal);
        return b;
    }

    private Banner FloodBanner(int waiting)
    {
        floodShown = waiting;
        var b = new Banner(Banner.FloodId, BannerCategory.Batch, "theuth", $"{waiting} agents need you — open the panel",
            "theuth", BannerLevel.Active, false, new ValueList<string>());
        live[b.Id] = new HashSet<string>(StringComparer.Ordinal);
        return b;
    }

    internal static string Label(AttentionItem item) => item.Kind.Tag switch
    {
        AttentionKindTag.Approval => "approval",
        AttentionKindTag.Ask => "question",
        AttentionKindTag.Decision => "decision",
        AttentionKindTag.Secret => "secret",
        AttentionKindTag.Handoff => "needs you at its desktop",
        AttentionKindTag.Review => "review",
        AttentionKindTag.Hire => "hire",
        AttentionKindTag.Finished => "finished",
        AttentionKindTag.Blocked => "blocked",
        AttentionKindTag.Budget => item.Detail?.StartsWith("paused", StringComparison.Ordinal) == true ? "paused · budget" : "budget 80 %",
        AttentionKindTag.Node => "unreachable",
        AttentionKindTag.Show => "show",
        AttentionKindTag.Resume => "resume",
        _ => item.Kind.RawValue,
    };
}
