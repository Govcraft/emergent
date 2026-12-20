using System.Runtime.InteropServices;

namespace Govcraft.Emergent;

internal static class Runner
{
    internal static async Task RunAsync(string kind, ClientOptions? options,
        Func<Connection, EmergentMessage?, CancellationToken, Task> callback, CancellationToken cancellationToken)
    {
        var settings = (options ?? new()).Resolve(kind);
        var policy = options?.Reconnect;
        policy?.Validate();
        using var stop = CancellationTokenSource.CreateLinkedTokenSource(cancellationToken);

        void Stop(PosixSignalContext signal)
        {
            signal.Cancel = true;
            _ = stop.CancelAsync();
        }

        using var terminate = PosixSignalRegistration.Create(PosixSignal.SIGTERM, Stop);
        using var interrupt = PosixSignalRegistration.Create(PosixSignal.SIGINT, Stop);
        var delay = policy?.InitialBackoff ?? TimeSpan.Zero;
        try
        {
            for (int attempt = 0; ; attempt++)
            {
                stop.Token.ThrowIfCancellationRequested();
                var retry = await SessionAsync(settings, policy, callback, stop.Token).ConfigureAwait(false);
                if (retry == null)
                    return;
                if (policy == null || attempt >= policy.MaxRetries)
                    throw new IOException("The Emergent reconnect budget was exhausted.", retry);
                await Task.Delay(delay, stop.Token).ConfigureAwait(false);
                delay = TimeSpan.FromTicks(Math.Min(policy.MaxBackoff.Ticks, delay.Ticks * 2));
            }
        }
        catch (OperationCanceledException) when (stop.IsCancellationRequested && !cancellationToken.IsCancellationRequested)
        {
            // SIGTERM and SIGINT are normal process shutdown.
        }
    }

    // Retry only admission capacity refusals and loss of an admitted socket.
    // A callback exception, including a failed publish, must never replay work.
    private static async Task<Exception?> SessionAsync(Settings settings, ReconnectPolicy? policy,
        Func<Connection, EmergentMessage?, CancellationToken, Task> callback, CancellationToken stop)
    {
        using var admission = CancellationTokenSource.CreateLinkedTokenSource(stop);
        admission.CancelAfter(policy?.AttemptTimeout ?? settings.Timeout);
        try
        {
            await using var client = await Connection.ConnectAsync(settings, admission.Token).ConfigureAwait(false);
            return await RunConnectedAsync(client, policy, callback, admission, stop).ConfigureAwait(false);
        }
        catch (OperationCanceledException error) when (admission.IsCancellationRequested && !stop.IsCancellationRequested)
        {
            throw new TimeoutException("The Emergent admission deadline expired.", error);
        }
    }

    private static async Task<Exception?> RunConnectedAsync(Connection client, ReconnectPolicy? policy,
        Func<Connection, EmergentMessage?, CancellationToken, Task> callback,
        CancellationTokenSource admission, CancellationToken stop)
    {
        Subscription? subscription = null;
        try
        {
            if (client.Settings.Kind == "source")
                await client.DiscoverAsync(admission.Token).ConfigureAwait(false);
            else
                subscription = await client.SubscribeAsync(null, admission.Token).ConfigureAwait(false);
        }
        catch (BrokerException error) when (policy != null && error.AdmissionRefused
                                             && error.ErrorCode == "CONNECTION_LIMIT_REACHED")
        {
            return error;
        }

        admission.CancelAfter(Timeout.InfiniteTimeSpan);
        stop.ThrowIfCancellationRequested();
        if (subscription == null)
        {
            using var session = CancellationTokenSource.CreateLinkedTokenSource(stop, client.Closed);
            try
            {
                await callback(client, null, session.Token).ConfigureAwait(false);
            }
            catch (OperationCanceledException) when (session.IsCancellationRequested && !stop.IsCancellationRequested)
            {
                // Producers may use cancellable delays. A lost socket ends the session.
            }
        }
        else
        {
            await foreach (var message in subscription.WithCancellation(stop).ConfigureAwait(false))
            {
                stop.ThrowIfCancellationRequested();
                await callback(client, message, stop).ConfigureAwait(false);
            }
        }

        stop.ThrowIfCancellationRequested();
        if (client.ShutdownRequested || client.IsClosing || client.Failure == null)
            return null;
        if (client.Failure is not IOException || policy == null || (subscription != null && !policy.Resubscribe))
            throw new IOException("The engine disconnected.", client.Failure);
        return client.Failure;
    }
}
