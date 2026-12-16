using Theuth.Companion.Rpc;

namespace Theuth.Companion.Core;

/// <summary>Swift <c>RailPills.swift:66,137-143</c>: when disconnected, every rail variant renders exactly one <c>5×5</c> critical dot under Settings/More and dims the rail to <c>0.62</c>.</summary>
public static class RailStatus
{
    public const double DisconnectedOpacity = 0.62;
    public const double DisconnectedDotSize = 5;

    public static bool SettingsDotVisible(RpcClient.State connection) => connection != RpcClient.State.Open;

    public static double RailOpacity(RpcClient.State connection) => SettingsDotVisible(connection) ? DisconnectedOpacity : 1.0;
}

