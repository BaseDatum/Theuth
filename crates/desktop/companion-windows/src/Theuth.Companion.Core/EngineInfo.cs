using System.ComponentModel;
using Theuth.Companion.Rpc;

namespace Theuth.Companion.Core;

/// <summary>Settings › Engine rows (Swift <c>SettingsWindow.engine</c>).</summary>
public static class EngineInfo
{
    public const string Unknown = "—";

    /// <summary>The hub's name from <c>mesh_status</c>; "—" until it is known or while no engine holds the lease.</summary>
    public static string HubName(MeshStatus? mesh) => mesh?.HubName is { Length: > 0 } n ? n : Unknown;

    /// <summary>Store properties that immediately refresh Settings › Engine live rows (01a24f41).</summary>
    public static bool ShouldRefreshOnStoreProperty(string? propertyName) =>
        propertyName is nameof(StoreModel.Connection) or nameof(StoreModel.Mesh);
}

/// <summary>
/// Portable live model for Settings › Engine (01a24f41): binds to <see cref="StoreModel"/> and refreshes
/// Connection, Hub, and Counts immediately when <see cref="StoreModel.Connection"/> or <see cref="StoreModel.Mesh"/> changes.
/// </summary>
public sealed class EnginePageModel : IDisposable
{
    private readonly StoreModel store;
    private bool disposed;

    public EnginePageModel(StoreModel store)
    {
        this.store = store;
        Refresh();
        store.PropertyChanged += OnStorePropertyChanged;
    }

    public string Connection { get; private set; } = "";
    public string Hub { get; private set; } = EngineInfo.Unknown;
    public string Counts { get; private set; } = "0 · 0 · 0";

    /// <summary>Raised whenever a live Engine row refreshes in response to a store change.</summary>
    public event Action? Changed;

    public void Refresh()
    {
        Connection = store.Connection.ToString().ToLowerInvariant();
        Hub = EngineInfo.HubName(store.Mesh);
        Counts = $"{store.Items.Count} · {store.Agents.Count} · {store.Activity.Count}";
    }

    private void OnStorePropertyChanged(object? sender, PropertyChangedEventArgs e)
    {
        if (!EngineInfo.ShouldRefreshOnStoreProperty(e.PropertyName)) return;
        Refresh();
        Changed?.Invoke();
    }

    public void Dispose()
    {
        if (disposed) return;
        disposed = true;
        store.PropertyChanged -= OnStorePropertyChanged;
    }
}
