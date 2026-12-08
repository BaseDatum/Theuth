using Xunit;
using Theuth.Companion.Core;

namespace Theuth.Companion.Core.Tests;

/// <summary>01a24e17: the island's white ghost — a capture-affinity change on a hidden window is deferred to its next show.</summary>
public sealed class CaptureAffinityGateTests
{
    [Fact]
    public void HiddenWindowChangeIsDeferredNotApplied()
    {
        var g = new CaptureAffinityGate(applied: true); // excluded from capture at creation
        Assert.False(g.Request(hidden: false, shown: false)); // the controller mirrors the saved eye state while the island is hidden
        Assert.True(g.Pending);
        Assert.True(g.Applied);
    }

    [Fact]
    public void DeferredChangeIsAppliedOnShow()
    {
        var g = new CaptureAffinityGate(applied: true);
        g.Request(hidden: false, shown: false);
        var shown = g.Shown();
        Assert.NotNull(shown);
        Assert.False(shown.Value);
        Assert.False(g.Pending);
        Assert.False(g.Applied);
        Assert.Null(g.Shown()); // nothing left to apply on the next show
    }

    [Fact]
    public void ShownWindowChangeIsAppliedAtOnce()
    {
        var g = new CaptureAffinityGate(applied: true);
        Assert.True(g.Request(hidden: false, shown: true));
        Assert.False(g.Applied);
        Assert.False(g.Request(hidden: false, shown: true)); // no change, no call
    }

    [Fact]
    public void ChangeBackWhileHiddenLeavesNothingPending()
    {
        var g = new CaptureAffinityGate(applied: true);
        g.Request(hidden: false, shown: false);
        g.Request(hidden: true, shown: false);
        Assert.False(g.Pending);
        Assert.Null(g.Shown());
    }
}
