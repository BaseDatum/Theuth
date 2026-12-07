using Theuth.Companion.Rpc;

namespace Theuth.Companion.Core;

/// <summary>01a24f13-a2b8 stage 2: the panel's modes (Mac <c>PanelMode</c>, PanelChatView.swift:7-12).</summary>
public enum PanelModeKind { Inbox, Chat, NewChat, Broadcast }

public sealed record PanelMode(PanelModeKind Kind, string? SessionId = null, string? Project = null)
{
    public static PanelMode Inbox { get; } = new(PanelModeKind.Inbox);
    public static PanelMode Chat(string session) => new(PanelModeKind.Chat, SessionId: session);
    public static PanelMode NewChat(string? project) => new(PanelModeKind.NewChat, Project: project);
    public static PanelMode Broadcast { get; } = new(PanelModeKind.Broadcast);
}

/// <summary>Broadcast's two targets (Mac <c>PanelBroadcastView.TargetChoice</c>): the header menu, not a recipient list.</summary>
public enum BroadcastTarget { Running, Roots }

public enum PanelKeyAction { None, Close, OpenSession }

/// <summary>What a key does to the panel: close (with focus returned to the previous window or not) or open a session in the main app.</summary>
public readonly record struct PanelKeyResult(PanelKeyAction Action, string? SessionId = null, bool ReturnFocus = false);

/// <summary>
/// The panel's mode state machine, copied from the Mac <c>PanelController</c> (AttentionPanel.swift:124-224, 229-249): opening a mode that is already
/// showing closes the panel (a toggle); Esc closes from any non-inbox mode and the mode resets to inbox; Ctrl+O exists in chat mode only and opens the
/// session in theuth (closing without returning focus); a new chat that was sent becomes the chat of its new session.
/// </summary>
public sealed class PanelModeState
{
    public PanelMode Mode { get; private set; } = PanelMode.Inbox;
    public bool IsOpen { get; private set; }

    /// <summary>Which mode a rail item opens (<c>null</c>: Inbox/Agents/Settings are not panel modes here; Inbox keeps stage 1's panel).</summary>
    public static PanelMode? ModeForRailItem(string id) => id switch
    {
        "broadcast" => PanelMode.Broadcast,
        "newChat" => PanelMode.NewChat(null),
        _ => null,
    };

    /// <summary>Open <paramref name="mode"/>; the same mode while open closes instead. Returns true when the panel is now open.</summary>
    public bool Open(PanelMode mode)
    {
        if (IsOpen && Mode == mode) { Close(); return false; }
        Mode = mode;
        IsOpen = true;
        return true;
    }

    public bool OpenChat(string session) { Mode = PanelMode.Chat(session); IsOpen = true; return true; } // Mac openChat: never a toggle
    public bool OpenNewChat(string? project) => Open(PanelMode.NewChat(Norm(project)));
    public bool OpenBroadcast() => Open(PanelMode.Broadcast);

    public void Close() { IsOpen = false; Mode = PanelMode.Inbox; }

    /// <summary>Esc: closes from any non-inbox mode, focus back to the previous window.</summary>
    public PanelKeyResult Esc()
    {
        if (!IsOpen || Mode.Kind == PanelModeKind.Inbox) return new(PanelKeyAction.None);
        Close();
        return new(PanelKeyAction.Close, ReturnFocus: true);
    }

    /// <summary>Ctrl+O: chat mode only — open the session in theuth, close the panel without taking focus back.</summary>
    public PanelKeyResult CtrlO()
    {
        if (!IsOpen || Mode.Kind != PanelModeKind.Chat || Mode.SessionId is not { } id) return new(PanelKeyAction.None);
        Close();
        return new(PanelKeyAction.OpenSession, id, ReturnFocus: false);
    }

    /// <summary>A new chat was created and its first message sent: the panel shows that session's chat.</summary>
    public void NewChatSent(string session) { if (IsOpen && Mode.Kind == PanelModeKind.NewChat) Mode = PanelMode.Chat(session); }

    private static string? Norm(string? p) => string.IsNullOrWhiteSpace(p) ? null : p.Trim();
}

public static class BroadcastRules
{
    /// <summary>The footer's "N chats matched" (Mac estimatedRecipients): non-archived roots; Running = running or live-running activity.</summary>
    public static int EstimateRecipients(IReadOnlyList<SessionSummary> sessions, IReadOnlyList<AgentInfo> activity, BroadcastTarget target)
    {
        var roots = sessions.Where(s => s.Parent is null && s.Desk is null && !s.Archived).ToList();
        if (target == BroadcastTarget.Roots) return roots.Count;
        return roots.Count(s => s.Running || activity.Any(a => a.Id == s.Id && a.Activity.Live && a.Activity.State.Kind == AgentStateKind.Running));
    }

    /// <summary>Send is enabled with text and at least one matched chat, and never while a send is in flight (deviation: the Mac sends to zero).</summary>
    public static bool CanSend(string? text, int recipients, bool sending) => !sending && recipients > 0 && !string.IsNullOrWhiteSpace(text);

    public static string TargetLabel(BroadcastTarget t) => t == BroadcastTarget.Running ? "Running chats" : "All top-level chats";

    public static string Footer(int n) => $"{n} {(n == 1 ? "chat" : "chats")} matched \u00b7 Esc close";

    public static string ReceiptText(int sent) => $"{sent} sent";
}
