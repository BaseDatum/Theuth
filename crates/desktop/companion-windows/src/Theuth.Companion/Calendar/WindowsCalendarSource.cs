using System.ComponentModel;
using System.Runtime.InteropServices;
using Microsoft.UI.Dispatching;
using Theuth.Companion.Core;
using Theuth.Companion.Rpc;
using Windows.ApplicationModel.Appointments;

namespace Theuth.Companion.Calendar;

/// <summary>
/// 158 §7.2: the Windows calendar source (WinRT <see cref="AppointmentStore"/>, read-only), mirroring macOS
/// <c>EventKitSource.swift</c>. Starts when the engine says <c>meeting.calendar.eventkit</c> is on (from
/// <c>calendar_settings_get</c> on connect and the <c>EventKit</c> bus event; defaults to false like macOS), requests
/// <see cref="AppointmentStoreAccessType.AllCalendarsReadOnly"/>, reports <c>calendar_source_state</c>, and pushes the
/// −1 … +14 day rolling window with <c>calendar_push</c> on start, on <c>StoreChanged</c> (debounced 2 s), on system
/// resume, and every 15 min.
/// </summary>
internal sealed class WindowsCalendarSource : IDisposable
{
    private readonly Store store;
    private readonly DispatcherQueue dispatcher;
    private readonly DispatcherQueueTimer debounceTimer;
    private readonly DispatcherQueueTimer refreshTimer;
    private AppointmentStore? appointmentStore;
    private bool enabled;
    private bool pushing;
    private bool pushAgain;
    private bool disposed;

    public WindowsCalendarSource(Store store, DispatcherQueue dispatcher)
    {
        this.store = store;
        this.dispatcher = dispatcher;
        debounceTimer = dispatcher.CreateTimer();
        debounceTimer.Interval = CalendarMapping.DebounceDelay;
        debounceTimer.IsRepeating = false;
        debounceTimer.Tick += (_, _) => Push();

        refreshTimer = dispatcher.CreateTimer();
        refreshTimer.Interval = CalendarMapping.RefreshInterval;
        refreshTimer.IsRepeating = true;
        refreshTimer.Tick += (_, _) => SchedulePush();

        store.PropertyChanged += OnStoreChanged;
        store.EventReceived += OnEvent;
        if (store.Connection == RpcClient.State.Open) Connected();
    }

    private void OnStoreChanged(object? sender, PropertyChangedEventArgs e)
    {
        if (disposed || e.PropertyName != nameof(StoreModel.Connection)) return;
        if (store.Connection == RpcClient.State.Open) Connected();
    }

    private void OnEvent(string type, byte[] json)
    {
        if (disposed) return;
        if (CalendarMapping.DecodeEventKitToggle(type, json) is bool on) SetEnabled(on);
    }

    private void Connected()
    {
        _ = ConnectedAsync();
    }

    private async Task ConnectedAsync()
    {
        try
        {
            var cfg = await store.Client.CalendarSettingsGetAsync().ConfigureAwait(false);
            dispatcher.TryEnqueue(() => { if (!disposed) SetEnabled(cfg.Eventkit, force: true); });
        }
        catch (Exception e)
        {
            Log.Write($"calendar: settings read failed: {e.GetType().Name}: {e.Message}");
        }
    }

    private void SetEnabled(bool on, bool force = false)
    {
        if (on == enabled && !force) return;
        enabled = on;
        if (!on)
        {
            Stop();
            return;
        }
        _ = StartAsync();
    }

    private async Task StartAsync()
    {
        var (apStore, state, error) = await OpenStoreAsync().ConfigureAwait(false);
        if (disposed) return;
        if (error is not null) Log.Write($"calendar: AppointmentManager.RequestStoreAsync failed: {error}");
        Log.Write($"calendar: winrt appointment store state={state}");
        try
        {
            await store.Client.CalendarSourceStateAsync(CalendarMapping.SourceId, state).ConfigureAwait(false);
        }
        catch (Exception e)
        {
            Log.Write($"calendar: state report failed: {e.GetType().Name}: {e.Message}");
        }
        if (apStore is null) return;

        dispatcher.TryEnqueue(() =>
        {
            if (disposed || !enabled) return;
            AttachStore(apStore);
            SchedulePush(immediate: true);
        });
    }

    /// <summary>
    /// Diagnostic probe (<c>--calendar-probe</c>): attempts <see cref="AppointmentManager.RequestStoreAsync"/> and a
    /// read-only query over the rolling window without pushing, logging the exact WinRT outcome or HRESULT error.
    /// </summary>
    public static async Task<string> ProbeAsync()
    {
        var (apStore, state, error) = await OpenStoreAsync().ConfigureAwait(false);
        if (apStore is null)
        {
            string msg = $"calendar-probe: state={state} error={error ?? "null store"}";
            Log.Write(msg);
            return msg;
        }
        try
        {
            var (start, end) = CalendarMapping.Window(DateTimeOffset.Now);
            var events = await ReadEventsAsync(apStore, start, end).ConfigureAwait(false);
            string msg = $"calendar-probe: state={state} count={events.Count}";
            Log.Write(msg);
            return msg;
        }
        catch (Exception e)
        {
            string msg = $"calendar-probe: FindAppointmentsAsync failed: {FormatError(e)}";
            Log.Write(msg);
            return msg;
        }
    }

    private static async Task<(AppointmentStore? Store, string State, string? Error)> OpenStoreAsync()
    {
        try
        {
            var apStore = await AppointmentManager.RequestStoreAsync(AppointmentStoreAccessType.AllCalendarsReadOnly);
            if (apStore is null) return (null, "denied", "RequestStoreAsync returned null");
            return (apStore, "granted", null);
        }
        catch (UnauthorizedAccessException e)
        {
            return (null, "denied", FormatError(e));
        }
        catch (COMException e)
        {
            // E_ACCESSDENIED (0x80070005) -> denied; APPMODEL_ERROR_NO_PACKAGE (0x80073D54) / other COM errors -> unavailable.
            string state = unchecked((uint)e.HResult) == 0x80070005u ? "denied" : "unavailable";
            return (null, state, FormatError(e));
        }
        catch (Exception e)
        {
            return (null, "unavailable", FormatError(e));
        }
    }

    private static string FormatError(Exception e) =>
        $"{e.GetType().Name} hr=0x{unchecked((uint)e.HResult):X8}: {e.Message}";

    private void AttachStore(AppointmentStore next)
    {
        if (appointmentStore is not null) appointmentStore.StoreChanged -= OnAppointmentStoreChanged;
        appointmentStore = next;
        appointmentStore.StoreChanged += OnAppointmentStoreChanged;
        if (!refreshTimer.IsRunning) refreshTimer.Start();
    }

    private void OnAppointmentStoreChanged(AppointmentStore sender, AppointmentStoreChangedEventArgs args)
    {
        if (disposed) return;
        dispatcher.TryEnqueue(() => { if (!disposed && enabled) SchedulePush(); });
    }

    /// <summary>Called on <c>WM_POWERBROADCAST</c> resume: mirrors macOS <c>NSWorkspace.didWakeNotification</c>.</summary>
    public void OnPowerResumed()
    {
        if (!disposed && enabled && appointmentStore is not null) SchedulePush();
    }

    private void Stop()
    {
        debounceTimer.Stop();
        refreshTimer.Stop();
        if (appointmentStore is not null)
        {
            appointmentStore.StoreChanged -= OnAppointmentStoreChanged;
            appointmentStore = null;
        }
    }

    private void SchedulePush(bool immediate = false)
    {
        debounceTimer.Stop();
        if (immediate) { Push(); return; }
        debounceTimer.Start();
    }

    private void Push()
    {
        if (disposed || !enabled || appointmentStore is null) return;
        if (pushing) { pushAgain = true; return; }
        pushing = true;
        var apStore = appointmentStore;
        _ = PushAsync(apStore);
    }

    private async Task PushAsync(AppointmentStore apStore)
    {
        try
        {
            var (start, end) = CalendarMapping.Window(DateTimeOffset.Now);
            var events = await ReadEventsAsync(apStore, start, end).ConfigureAwait(false);
            uint written = await store.Client.CalendarPushAsync(
                CalendarMapping.SourceId,
                (CalendarMapping.Rfc3339(start), CalendarMapping.Rfc3339(end)),
                events).ConfigureAwait(false);
            Log.Write($"calendar: pushed {events.Count} events ({written} rows)");
        }
        catch (Exception e)
        {
            Log.Write($"calendar: push failed: {FormatError(e)}");
        }
        finally
        {
            dispatcher.TryEnqueue(() =>
            {
                pushing = false;
                if (pushAgain && !disposed && enabled)
                {
                    pushAgain = false;
                    SchedulePush();
                }
            });
        }
    }

    private static async Task<List<CalEvent>> ReadEventsAsync(AppointmentStore apStore, DateTimeOffset start, DateTimeOffset end)
    {
        var opts = new FindAppointmentsOptions { IncludeHidden = false };
        foreach (var prop in new[]
        {
            AppointmentProperties.Subject,
            AppointmentProperties.StartTime,
            AppointmentProperties.Duration,
            AppointmentProperties.AllDay,
            AppointmentProperties.Location,
            AppointmentProperties.Details,
            AppointmentProperties.Uri,
            AppointmentProperties.Organizer,
            AppointmentProperties.Invitees,
            AppointmentProperties.IsCanceledMeeting,
            AppointmentProperties.OriginalStartTime,
            AppointmentProperties.Recurrence,
        })
        {
            opts.FetchProperties.Add(prop);
        }

        var appts = await apStore.FindAppointmentsAsync(start, end - start, opts);
        var list = new List<CalEvent>(appts.Count);
        foreach (var a in appts)
        {
            list.Add(CalendarMapping.ToCalEvent(ToFields(a)));
        }
        return list;
    }

    private static CalendarEventFields ToFields(Appointment a)
    {
        string uid = !string.IsNullOrWhiteSpace(a.RoamingId) ? a.RoamingId : a.LocalId;
        var start = a.StartTime;
        var end = start + a.Duration;
        DateTimeOffset? occurrence = a.Recurrence is not null || a.OriginalStartTime is not null
            ? (a.OriginalStartTime ?? a.StartTime)
            : null;
        var organizer = a.Organizer is { } org
            ? new CalendarPerson(org.DisplayName, org.Address)
            : null;
        var attendees = a.Invitees is { Count: > 0 } inv
            ? inv.Select(i => new CalendarPerson(i.DisplayName, i.Address, MapStatus(i.Response))).ToArray()
            : Array.Empty<CalendarPerson>();
        return new CalendarEventFields(
            Uid: uid,
            Title: a.Subject,
            Start: start,
            End: end,
            IsAllDay: a.AllDay,
            Tz: TimeZoneInfo.Local.Id,
            Location: a.Location,
            Notes: a.Details,
            Url: a.Uri,
            Organizer: organizer,
            Attendees: attendees,
            Occurrence: occurrence,
            Cancelled: a.IsCanceledMeeting);
    }

    private static CalendarResponseStatus MapStatus(AppointmentParticipantResponse response) => response switch
    {
        AppointmentParticipantResponse.Accepted => CalendarResponseStatus.Accepted,
        AppointmentParticipantResponse.Tentative => CalendarResponseStatus.Tentative,
        AppointmentParticipantResponse.Declined => CalendarResponseStatus.Declined,
        AppointmentParticipantResponse.None => CalendarResponseStatus.Pending,
        _ => CalendarResponseStatus.Unknown,
    };

    public void Dispose()
    {
        if (disposed) return;
        disposed = true;
        store.PropertyChanged -= OnStoreChanged;
        store.EventReceived -= OnEvent;
        Stop();
    }
}
