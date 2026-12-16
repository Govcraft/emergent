package emergent

import (
	"context"
	"errors"
	"fmt"
	"math"
	"net"
	"os/signal"
	"slices"
	"syscall"
	"time"
)

// ReconnectPolicy bounds a single RunReconnecting call. Each new connection
// after the first spends one retry. Successful sessions do not refill it.
// Start with DefaultReconnectPolicy and set Resubscribe for handlers and sinks
// that should restore their original subscriptions on a new connection.
type ReconnectPolicy struct {
	MaxRetries     int
	InitialBackoff time.Duration
	MaxBackoff     time.Duration
	AttemptTimeout time.Duration
	Resubscribe    bool
	SocketPath     string
}

// DefaultReconnectPolicy permits three retries, starting at 100 ms and doubling
// up to two seconds. Each dial and handshake together have a 30 second deadline.
func DefaultReconnectPolicy() ReconnectPolicy {
	return ReconnectPolicy{
		MaxRetries:     3,
		InitialBackoff: 100 * time.Millisecond,
		MaxBackoff:     2 * time.Second,
		AttemptTimeout: defaultTimeout,
	}
}

func (p ReconnectPolicy) validate() error {
	if p.MaxRetries < 0 || uint64(p.MaxRetries) > math.MaxUint32 {
		return errors.New("MaxRetries must be between 0 and 4294967295")
	}
	if p.InitialBackoff <= 0 || p.MaxBackoff < p.InitialBackoff || p.AttemptTimeout <= 0 {
		return errors.New("require positive AttemptTimeout and 0 < InitialBackoff <= MaxBackoff")
	}
	return nil
}

// RunReconnectingSource invokes fn once per admitted connection. Keep durable
// in-process state outside fn. Return nil when the session context is cancelled
// by EOF to permit reconnection. A callback error, explicit close, normal early
// return, process signal or parent context cancellation ends the run.
func RunReconnectingSource(ctx context.Context, name string, policy ReconnectPolicy, fn SourceRunFunc) error {
	return policy.run(ctx, resolveName(name, "source"), PrimitiveKindSource, nil,
		func(ctx context.Context, client *baseClient, _ *MessageStream) error {
			session, cancel := context.WithCancel(ctx)
			defer cancel()
			client.mu.Lock()
			client.stopSession = cancel
			if client.connectionLost || client.shutdownRequested {
				cancel()
			}
			client.mu.Unlock()
			return fn(session, &EmergentSource{baseClient: client})
		})
}

// RunReconnectingHandler processes messages with a fresh handler per session.
// Enable Resubscribe to restore exact and wildcard topics after a dropped
// connection. A callback error always ends the run. No publish is replayed.
func RunReconnectingHandler(ctx context.Context, name string, subscriptions []string, policy ReconnectPolicy, fn HandlerProcessFunc) error {
	return policy.run(ctx, resolveName(name, "handler"), PrimitiveKindHandler, subscriptions,
		func(ctx context.Context, client *baseClient, stream *MessageStream) error {
			handler := &EmergentHandler{baseClient: client}
			return consumeSession(ctx, stream, func(msg *EmergentMessage) error { return fn(msg, handler) })
		})
}

// RunReconnectingSink consumes messages. Enable Resubscribe to restore exact
// and wildcard topics on a new connection. A matching system.shutdown always
// ends the run, even if the engine closes the socket immediately afterward.
func RunReconnectingSink(ctx context.Context, name string, subscriptions []string, policy ReconnectPolicy, fn SinkConsumeFunc) error {
	return policy.run(ctx, resolveName(name, "sink"), PrimitiveKindSink, subscriptions,
		func(ctx context.Context, _ *baseClient, stream *MessageStream) error {
			return consumeSession(ctx, stream, fn)
		})
}

func consumeSession(ctx context.Context, stream *MessageStream, fn SinkConsumeFunc) error {
	defer stream.Close()
	for {
		select {
		case <-ctx.Done():
			return nil
		case msg, open := <-stream.C():
			if !open || ctx.Err() != nil {
				return nil
			}
			if err := fn(msg); err != nil {
				return err
			}
		}
	}
}

type serveSession func(context.Context, *baseClient, *MessageStream) error

func (p ReconnectPolicy) run(parent context.Context, name string, kind PrimitiveKind, topics []string, serve serveSession) error {
	if err := p.validate(); err != nil {
		return err
	}
	ctx, stop := signal.NotifyContext(parent, syscall.SIGTERM, syscall.SIGINT)
	defer stop()
	if p.SocketPath == "" {
		path, err := GetSocketPath()
		if err != nil {
			return err
		}
		p.SocketPath = path
	}
	topics = slices.Clone(topics)
	delay := p.InitialBackoff
	for attempt := 0; ; attempt++ {
		if ctx.Err() != nil {
			return parent.Err()
		}
		reason, err := p.session(ctx, name, kind, topics, serve)
		if ctx.Err() != nil {
			return parent.Err()
		}
		if err != nil || reason == "" {
			return err
		}
		if attempt == p.MaxRetries {
			return &ConnectionError{Msg: fmt.Sprintf("%s: reconnect budget exhausted after %d retries", reason, attempt)}
		}
		select {
		case <-ctx.Done():
			return parent.Err()
		case <-time.After(delay):
		}
		// Double without overflowing time.Duration.
		delay += min(delay, p.MaxBackoff-delay)
	}
}

// A nonempty reason is the only way to request another session. A fresh client
// prevents an in-flight publish or a stale reader from moving to another socket.
func (p ReconnectPolicy) session(ctx context.Context, name string, kind PrimitiveKind, topics []string, serve serveSession) (string, error) {
	client := newBaseClient(name, kind, nil)
	admission, cancel := context.WithTimeout(ctx, p.AttemptTimeout)
	defer cancel()
	if err := client.connectContext(admission, &ConnectOptions{SocketPath: p.SocketPath}); err != nil {
		client.logger.Close()
		return "", err
	}
	defer client.close()
	stream, err := client.admit(admission, topics)
	cancel()
	if err != nil {
		var connection *ConnectionError
		client.mu.Lock()
		refusal, stopped := client.rejection, client.shutdownRequested
		client.mu.Unlock()
		if refusal != nil && !stopped && errors.As(err, &connection) {
			if refusal.ErrorCode == "CONNECTION_LIMIT_REACHED" {
				return "engine connection limit reached", nil
			}
			return "", &ConnectionError{Msg: errorFrameText(refusal.Body), Err: err}
		}
		return "", err
	}
	if ctx.Err() != nil {
		return "", ctx.Err()
	}
	if err := serve(ctx, client, stream); err != nil {
		return "", err
	}
	client.mu.Lock()
	dropped := client.connectionLost && !client.disposed && !client.shutdownRequested
	client.mu.Unlock()
	if !dropped {
		return "", nil
	}
	if kind != PrimitiveKindSource && !p.Resubscribe {
		return "", &ConnectionError{Msg: "engine disconnected, resubscribe disabled"}
	}
	return "engine disconnected", nil
}

func (c *baseClient) admit(ctx context.Context, topics []string) (*MessageStream, error) {
	var stream *MessageStream
	var err error
	if c.primitiveKind == PrimitiveKindSource {
		// The first application publish must never serve as the admission probe.
		_, err = c.discoverInternal(ctx)
	} else {
		stream, err = c.subscribeInternal(ctx, topics)
	}
	// A refusal can be sent before our first write. Let the reader pick it
	// up on this same socket before classifying a failed write.
	var op *net.OpError
	if errors.As(err, &op) && op.Op == "write" {
		select {
		case <-ctx.Done():
			return nil, ctx.Err()
		case <-c.readDone:
		}
	}
	return stream, err
}
