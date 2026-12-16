using System.Text.Json;
using Theuth.Companion.Core;
using Theuth.Companion.Rpc;

namespace Theuth.Companion.AnyApp;

/// <summary>
/// 153 §14.3's companion-local keys that any-app delivery reads (H3-CC names): <c>dictateAnywhereEnabled</c> (default on),
/// <c>leaveTextOnClipboard</c> (default off — §13.3 step 5 is skipped when on), <c>checkPasteLanded</c> (default on — §13.4's triple),
/// <c>appProfiles</c> (JSON <c>[AppProfile]</c>, the wire shape). Settings › Dictation (W153B's page, W153D's rows in SettingsWindow.153D.cs) writes them; this reads them live from the ONE
/// settings store (SettingsModel.Shared's), so a change applies at the next gesture.
/// </summary>
internal sealed class AnyAppPrefs
{
    public const string DictateAnywhereEnabledKey = "dictateAnywhereEnabled";
    public const string LeaveTextOnClipboardKey = "leaveTextOnClipboard";
    public const string CheckPasteLandedKey = "checkPasteLanded";
    public const string AppProfilesKey = "appProfiles";
    /// <summary>§8.6 (H3-D2, the Mac's key): toggle Play/Pause at a non-refused press and again at the finish; opt-in, default off.</summary>
    public const string PauseMediaKey = "pauseMediaWhileDictating";
    /// <summary>Windows: injected keystrokes are lossy in Win11 Notepad (live rounds 1, 4, 5), so the lease is the default delivery;
    /// paced direct typing (§13.2) only when this is on.</summary>
    public const string DirectInsertionKey = "directInsertion";

    private readonly SettingsStore store;

    public AnyAppPrefs(SettingsStore store) => this.store = store;

    public bool Enabled => !store.Contains(DictateAnywhereEnabledKey) || store.Bool(DictateAnywhereEnabledKey);

    public bool LeaveTextOnClipboard => store.Contains(LeaveTextOnClipboardKey) && store.Bool(LeaveTextOnClipboardKey);

    public bool CheckPasteLanded => !store.Contains(CheckPasteLandedKey) || store.Bool(CheckPasteLandedKey);
    public bool PauseMedia => store.Contains(PauseMediaKey) && store.Bool(PauseMediaKey);
    public bool DirectInsertion => store.Contains(DirectInsertionKey) && store.Bool(DirectInsertionKey);

    /// <summary>The user's per-app rows (an unreadable value is no rows, never an exception).</summary>
    public IReadOnlyList<AppProfile> Profiles
    {
        get
        {
            string? json = store.Object(AppProfilesKey) switch
            {
                JsonElement e when e.ValueKind == JsonValueKind.Array => e.GetRawText(),
                string s => s,
                _ => null,
            };
            if (json is null) return Array.Empty<AppProfile>();
            try
            {
                return TheuthJson.Deserialize<List<AppProfile>>(json);
            }
            catch (Exception e) when (e is JsonException or NotSupportedException or InvalidOperationException)
            {
                Log.Write($"anyapp: {AppProfilesKey} unreadable ({e.Message}) — no per-app rows");
                return Array.Empty<AppProfile>();
            }
        }
    }

    /// <summary>The user's row for <paramref name="exe"/> (id = the exe name, with or without ".exe"), or null.</summary>
    public AppProfile? Find(string exe) => Profiles.FirstOrDefault(p => AppMatch.Same(p.Id, exe));

    /// <summary>
    /// The row sent with <c>dictation_start</c> / <c>rewrite</c>: an explicit per-app row respects its own <c>Terminal</c> flag
    /// (so a user can uncheck <c>terminal</c> on a built-in terminal); the <c>any_app</c> fallback and synthesized rows OR the heuristic.
    /// </summary>
    public AppProfile ProfileFor(string exe, string app) => AppProfileList.Resolve(exe, app, Profiles);

    public string Describe() =>
        $"enabled={(Enabled ? "on" : "off")} leaveTextOnClipboard={(LeaveTextOnClipboard ? "on" : "off")} checkPasteLanded={(CheckPasteLanded ? "on" : "off")} pauseMedia={(PauseMedia ? "on" : "off")} directInsertion={(DirectInsertion ? "on" : "off")} profiles={Profiles.Count}";
}