using Theuth.Companion.Rpc;

namespace Theuth.Companion.Core;

/// <summary>Swift <c>RailPills.swift:137</c>: <c>item.kind == .settings, !connectionOpen</c> → a red dot on the rail's settings/status item.</summary>
public static class RailStatus
{
    public static bool SettingsDotVisible(RpcClient.State connection) => connection != RpcClient.State.Open;
}
