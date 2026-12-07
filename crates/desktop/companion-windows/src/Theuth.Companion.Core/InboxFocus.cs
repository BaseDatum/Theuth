using Theuth.Companion.Rpc;

namespace Theuth.Companion.Core;

/// <summary>Swift <c>W1Install</c> inbox tap: <c>store.rail.needsYou.first</c> — the OLDEST item that needs you — is focused first.</summary>
public static class InboxFocus
{
    public static AttentionItem? OldestNeedsYou(IEnumerable<AttentionItem> items) =>
        items.Where(i => i.Kind.NeedsYou).OrderBy(i => i.WaitingSince).ThenBy(i => i.Id, StringComparer.Ordinal).FirstOrDefault();
}
