namespace Theuth.Companion.Core;

/// <summary>Settings › Engine rows (Swift <c>SettingsWindow.engine</c>).</summary>
public static class EngineInfo
{
    public const string Unknown = "—";

    /// <summary>The hub's name from <c>mesh_status</c>; "—" until it is known or while no engine holds the lease.</summary>
    public static string HubName(MeshStatus? mesh) => mesh?.HubName is { Length: > 0 } n ? n : Unknown;
}
