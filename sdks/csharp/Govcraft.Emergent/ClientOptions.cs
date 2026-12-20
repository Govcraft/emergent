namespace Govcraft.Emergent;

/// <summary>Optional overrides for the environment supplied by the engine.</summary>
public sealed record ClientOptions
{
    /// <summary>Override EMERGENT_NAME. Must match the configured primitive name.</summary>
    public string? Name { get; init; }
    /// <summary>Unix socket path. Defaults to EMERGENT_SOCKET.</summary>
    public string? SocketPath { get; init; }
    /// <summary>Override EMERGENT_SUBSCRIBES for subscribers that omit the topic list.</summary>
    public IReadOnlyList<string>? Subscriptions { get; init; }
    /// <summary>Override EMERGENT_PUBLISHES for choosing an output. This cannot grant permissions.</summary>
    public IReadOnlyList<string>? Publications { get; init; }
    /// <summary>Deadline for dialing or finishing one request, including the write. Defaults to 30 seconds.</summary>
    public TimeSpan RequestTimeout { get; init; } = TimeSpan.FromSeconds(30);
    /// <summary>Incoming queue capacity. When full, new messages increment Subscription.Dropped.</summary>
    public int BufferCapacity { get; init; } = 256;
    /// <summary>Parse exec-source stdout as JSON or plain text. Defaults to EMERGENT_UNWRAP_STDOUT.</summary>
    public bool? UnwrapStdout { get; init; }

    /// <summary>Only RunAsync uses this policy. A direct connection always represents one socket.</summary>
    public ReconnectPolicy? Reconnect { get; init; }

    internal Settings Resolve(string kind)
    {
        var name = Name ?? Environment.GetEnvironmentVariable("EMERGENT_NAME") ?? kind;
        Topics.ValidateName(name);
        string? path = SocketPath ?? Environment.GetEnvironmentVariable("EMERGENT_SOCKET");
        if (string.IsNullOrWhiteSpace(path))
            throw new InvalidOperationException("Run under Emergent or specify SocketPath. EMERGENT_SOCKET is empty.");
        ArgumentOutOfRangeException.ThrowIfLessThan(BufferCapacity, 1);
        ValidateTimeout(RequestTimeout, nameof(RequestTimeout));
        return new(name, kind, path, RequestTimeout, BufferCapacity,
            Subscriptions?.ToArray() ?? ReadList("EMERGENT_SUBSCRIBES"),
            Publications?.ToArray() ?? ReadList("EMERGENT_PUBLISHES"),
            UnwrapStdout ?? ParseFlag(Environment.GetEnvironmentVariable("EMERGENT_UNWRAP_STDOUT")));
    }

    private static string[] ReadList(string name) =>
        Environment.GetEnvironmentVariable(name)?.Split(',', StringSplitOptions.TrimEntries | StringSplitOptions.RemoveEmptyEntries) ?? [];

    internal static bool ParseFlag(string? value) =>
        value?.Trim() is { } flag && (flag == "1" || flag.Equals("true", StringComparison.OrdinalIgnoreCase));

    internal static void ValidateTimeout(TimeSpan value, string name)
    {
        if (value.TotalMilliseconds is < 1 or > 4294967294)
            throw new ArgumentOutOfRangeException(name, "Expected a positive duration that fits a timer.");
    }
}

internal sealed record Settings(string Name, string Kind, string SocketPath, TimeSpan Timeout,
    int BufferCapacity, string[] Subscriptions, string[] Publications, bool UnwrapStdout)
{
    public string Output => Publications.Length == 1 ? Publications[0] :
        throw new InvalidOperationException("Declare exactly one output in publishes or pass a topic to PublishAsync.");
}

/// <summary>Opt in to a bounded number of new sessions. A successful connection never resets the budget.</summary>
public sealed record ReconnectPolicy
{
    /// <summary>Maximum additional attempts across the run. Defaults to three.</summary>
    public int MaxRetries { get; init; } = 3;
    /// <summary>Delay before the first retry. Defaults to 100 milliseconds.</summary>
    public TimeSpan InitialBackoff { get; init; } = TimeSpan.FromMilliseconds(100);
    /// <summary>Cap on the doubling retry delay. Defaults to two seconds.</summary>
    public TimeSpan MaxBackoff { get; init; } = TimeSpan.FromSeconds(2);
    /// <summary>Deadline covering the dial and admission handshake. Defaults to 30 seconds.</summary>
    public TimeSpan AttemptTimeout { get; init; } = TimeSpan.FromSeconds(30);
    /// <summary>Restore original topics after a dropped handler or sink connection. Defaults to false.</summary>
    public bool Resubscribe { get; init; }

    internal void Validate()
    {
        ArgumentOutOfRangeException.ThrowIfNegative(MaxRetries);
        ClientOptions.ValidateTimeout(InitialBackoff, nameof(InitialBackoff));
        ClientOptions.ValidateTimeout(MaxBackoff, nameof(MaxBackoff));
        ClientOptions.ValidateTimeout(AttemptTimeout, nameof(AttemptTimeout));
        ArgumentOutOfRangeException.ThrowIfLessThan(MaxBackoff, InitialBackoff);
    }
}

/// <summary>A broker refusal. ErrorCode contains the structured code, for example ACCESS_DENIED.</summary>
public sealed class BrokerException : Exception
{
    /// <summary>Engine rejection code, if provided.</summary>
    public string? ErrorCode { get; }
    /// <summary>True only when the engine rejected the entire connection.</summary>
    public bool AdmissionRefused { get; }

    internal BrokerException(string message, string? code, bool admission = false) : base(message) =>
        (ErrorCode, AdmissionRefused) = (code, admission);
}

/// <summary>Outcomes of unconfirmed publications in a single session, excluding regular acknowledged publishes.</summary>
public readonly record struct PublishStats(long Accepted, long Rejected, long Unanswered);

/// <summary>The IPC actors and message classes exposed by the engine.</summary>
public sealed record DiscoveryInfo(IReadOnlyList<string> Actors, IReadOnlyList<string> MessageTypes);

/// <summary>One configured primitive in a topology snapshot.</summary>
public sealed record TopologyPrimitive(string Name, string Kind, string State, IReadOnlyList<string> Publishes,
    IReadOnlyList<string> Subscribes, uint? Pid, string? Error);
