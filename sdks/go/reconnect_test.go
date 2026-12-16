package emergent

import (
	"context"
	"encoding/binary"
	"errors"
	"fmt"
	"io"
	"net"
	"strings"
	"testing"
	"time"
)

// A real Unix peer exercises refusals sent before the client writes anything,
// including the race between a broken pipe and the reader seeing the reason.
type reconnectPeer struct {
	*net.UnixConn
	t *testing.T
}

func acceptPeer(t *testing.T, listener *net.UnixListener) reconnectPeer {
	t.Helper()
	deadline := time.Now().Add(2 * time.Second)
	if err := listener.SetDeadline(deadline); err != nil {
		t.Fatal(err)
	}
	conn, err := listener.AcceptUnix()
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { conn.Close() })
	if err := conn.SetDeadline(deadline); err != nil {
		t.Fatal(err)
	}
	return reconnectPeer{conn, t}
}

func (p reconnectPeer) receive(kind byte) map[string]any {
	p.t.Helper()
	header := make([]byte, HeaderSize)
	if _, err := io.ReadFull(p, header); err != nil {
		p.t.Fatal(err)
	}
	body := make([]byte, binary.BigEndian.Uint32(header))
	if _, err := io.ReadFull(p, body); err != nil {
		p.t.Fatal(err)
	}
	frame, err := TryDecodeFrame(append(header, body...))
	if err != nil || frame == nil || frame.MsgType != kind {
		p.t.Fatalf("expected frame %d, got %+v, %v", kind, frame, err)
	}
	return frame.Payload.(map[string]any)
}

func (p reconnectPeer) send(kind byte, body any) {
	p.t.Helper()
	frame, err := EncodeFrame(kind, body, FormatJSON)
	if err != nil {
		p.t.Fatal(err)
	}
	if _, err := p.Write(frame); err != nil {
		p.t.Fatal(err)
	}
}

func (p reconnectPeer) refuse() {
	p.send(MsgTypeError, IpcResponse{
		CorrelationID: "__acton_connection_rejected__", Error: "full",
		ErrorCode: "CONNECTION_LIMIT_REACHED",
	})
	p.Close()
}

func (p reconnectPeer) ok(request map[string]any) {
	p.send(MsgTypeResponse, IpcResponse{CorrelationID: request["correlation_id"].(string), Success: true})
}

func (p reconnectPeer) subscribe(patterns bool) {
	request := p.receive(MsgTypeSubscribe)
	if got := fmt.Sprint(request["message_types"]); got != "[task.input system.shutdown]" {
		p.t.Fatalf("unexpected exact topics %s", got)
	}
	p.ok(request)
	if patterns {
		request = p.receive(MsgTypeSubscribePatterns)
		if got := fmt.Sprint(request["patterns"]); got != "[task.*]" {
			p.t.Fatalf("unexpected wildcard topics %s", got)
		}
		p.ok(request)
	}
}

func (p reconnectPeer) push(topic string, payload any) {
	p.send(MsgTypePush, map[string]any{
		"notification_id": "push_1", "message_type": topic,
		"payload": map[string]any{
			"id": "msg_01m2xt2bjje7gtk69d6b7zqcdp", "message_type": topic,
			"source": "test", "timestamp_ms": 1758318001000, "payload": payload,
		},
	})
}

func testPolicy() ReconnectPolicy {
	p := DefaultReconnectPolicy()
	p.InitialBackoff = 5 * time.Millisecond
	p.MaxBackoff = 10 * time.Millisecond
	p.Resubscribe = true
	return p
}

func runInBackground(t *testing.T, run func(context.Context) error) (context.CancelFunc, <-chan error) {
	t.Helper()
	ctx, cancel := context.WithTimeout(context.Background(), 3*time.Second)
	t.Cleanup(cancel)
	finished := make(chan error, 1)
	go func() { finished <- run(ctx) }()
	return cancel, finished
}

func TestReconnectHandlerRestoresTopicsAndNeverReplays(t *testing.T) {
	listener := engineListener(t)
	topics := []string{"task.input", "task.*"}
	var seen []string
	_, done := runInBackground(t, func(ctx context.Context) error {
		return RunReconnectingHandler(ctx, "worker", topics, testPolicy(), func(msg *EmergentMessage, handler *EmergentHandler) error {
			seen = append(seen, msg.Payload.(string))
			topics[0] = "changed"
			out, err := NewMessage("task.result")
			if err != nil {
				return err
			}
			err = handler.PublishAck(ctx, out.WithPayload(msg.Payload))
			if len(seen) == 1 {
				if err == nil {
					return errors.New("uncertain publish succeeded")
				}
				return nil
			}
			return err
		})
	})

	acceptPeer(t, listener).refuse()
	for _, value := range []string{"first", "second"} {
		peer := acceptPeer(t, listener)
		peer.subscribe(true)
		peer.push("system.shutdown", map[string]any{"kind": "sink"})
		peer.push("task.input", value)
		request := peer.receive(MsgTypeRequest)
		wire := request["payload"].(map[string]any)["inner"].(map[string]any)
		if wire["payload"] != value {
			t.Fatalf("expected %s, got %+v", value, wire)
		}
		if value == "second" {
			peer.ok(request)
			peer.push("system.shutdown", map[string]any{"kind": "Handler"})
		}
		peer.Close()
	}
	if err := <-done; err != nil || fmt.Sprint(seen) != "[first second]" {
		t.Fatalf("events %v, error %v", seen, err)
	}
}

func TestReconnectSourceUsesFreshSessions(t *testing.T) {
	listener := engineListener(t)
	started := make(chan *EmergentSource, 2)
	_, done := runInBackground(t, func(ctx context.Context) error {
		return RunReconnectingSource(ctx, "sensor", testPolicy(), func(session context.Context, source *EmergentSource) error {
			started <- source
			<-session.Done()
			return nil
		})
	})
	acceptPeer(t, listener).refuse()
	var previous *EmergentSource
	for session := 1; session <= 2; session++ {
		peer := acceptPeer(t, listener)
		request := peer.receive(MsgTypeDiscover)
		if len(started) != 0 {
			t.Fatal("source invoked before admission")
		}
		peer.ok(request)
		select {
		case source := <-started:
			if previous == source {
				t.Fatal("source reused across connections")
			}
			previous = source
		case <-time.After(time.Second):
			t.Fatal("source did not start")
		}
		if session == 2 {
			peer.push("system.shutdown", map[string]any{"kind": "source"})
		}
		peer.Close()
	}
	if err := <-done; err != nil {
		t.Fatal(err)
	}
}

func noEvent(*EmergentMessage) error {
	return errors.New("unexpected message")
}

func TestReconnectSinkSharesOneBudget(t *testing.T) {
	for _, restore := range []bool{false, true} {
		t.Run(fmt.Sprint(restore), func(t *testing.T) {
			listener := engineListener(t)
			policy := testPolicy()
			policy.Resubscribe = restore
			policy.MaxRetries = 2
			_, done := runInBackground(t, func(ctx context.Context) error {
				return RunReconnectingSink(ctx, "audit", []string{"task.input"}, policy, noEvent)
			})
			acceptPeer(t, listener).refuse()
			peer := acceptPeer(t, listener)
			peer.subscribe(false)
			peer.Close()
			want := "resubscribe disabled"
			if restore {
				peer = acceptPeer(t, listener)
				peer.subscribe(false)
				peer.Close()
				want = "exhausted"
			}
			if err := <-done; err == nil || !strings.Contains(err.Error(), want) {
				t.Fatalf("expected %s, got %v", want, err)
			}
		})
	}
}

func TestReconnectCorrelatedErrorsAreTerminal(t *testing.T) {
	for _, code := range []string{"UNAUTHORIZED", "PARSE_ERROR", "CONNECTION_LIMIT_REACHED"} {
		t.Run(code, func(t *testing.T) {
			listener := engineListener(t)
			_, done := runInBackground(t, func(ctx context.Context) error {
				return RunReconnectingSink(ctx, "audit", nil, testPolicy(), noEvent)
			})
			peer := acceptPeer(t, listener)
			request := peer.receive(MsgTypeSubscribe)
			peer.send(MsgTypeError, IpcResponse{
				CorrelationID: request["correlation_id"].(string), Error: "full", ErrorCode: code,
			})
			peer.Close()
			var refusal *SubscriptionError
			if err := <-done; !errors.As(err, &refusal) || refusal.Msg != "full" {
				t.Fatalf("expected terminal subscription failure, got %v", err)
			}
		})
	}
}

func TestReconnectMissingSocketAndSilentPeerAreTerminal(t *testing.T) {
	listener := engineListener(t)
	policy := testPolicy()
	policy.SocketPath = listener.Addr().String() + "-missing"
	var missing *SocketNotFoundError
	if err := RunReconnectingSink(context.Background(), "audit", nil, policy, noEvent); !errors.As(err, &missing) {
		t.Fatalf("expected missing socket, got %v", err)
	}
	policy.SocketPath = listener.Addr().String()
	policy.AttemptTimeout = 50 * time.Millisecond
	_, done := runInBackground(t, func(ctx context.Context) error {
		return RunReconnectingSink(ctx, "audit", nil, policy, noEvent)
	})
	peer := acceptPeer(t, listener)
	peer.receive(MsgTypeSubscribe)
	if err := <-done; !errors.Is(err, context.DeadlineExceeded) {
		t.Fatalf("expected deadline, got %v", err)
	}
	if _, err := peer.Read(make([]byte, 1)); !errors.Is(err, io.EOF) {
		t.Fatalf("expected EOF, got %v", err)
	}
}

func TestReconnectCancellation(t *testing.T) {
	for _, phase := range []string{"admission", "active", "backoff"} {
		t.Run(phase, func(t *testing.T) {
			listener := engineListener(t)
			policy := testPolicy()
			policy.InitialBackoff, policy.MaxBackoff = time.Second, time.Second
			cancel, done := runInBackground(t, func(ctx context.Context) error {
				return RunReconnectingSink(ctx, "audit", []string{"task.input"}, policy, noEvent)
			})
			peer := acceptPeer(t, listener)
			switch phase {
			case "active":
				peer.subscribe(false)
			case "admission":
				peer.receive(MsgTypeSubscribe)
			case "backoff":
				peer.refuse()
			}
			time.Sleep(10 * time.Millisecond)
			cancel()
			select {
			case err := <-done:
				if !errors.Is(err, context.Canceled) {
					t.Fatalf("expected cancellation, got %v", err)
				}
			case <-time.After(500 * time.Millisecond):
				t.Fatal("cancellation blocked")
			}
			if phase != "backoff" {
				if _, err := peer.Read(make([]byte, 1)); !errors.Is(err, io.EOF) {
					t.Fatalf("expected EOF, got %v", err)
				}
			}
		})
	}
}

func TestReconnectPolicyBounds(t *testing.T) {
	policy := DefaultReconnectPolicy()
	policy.MaxRetries = -1
	if policy.validate() == nil {
		t.Fatal("negative retry budget accepted")
	}
	policy = DefaultReconnectPolicy()
	policy.InitialBackoff = policy.MaxBackoff + 1
	if policy.validate() == nil {
		t.Fatal("inverted bounds accepted")
	}
}

func TestReconnectConnectionLevelDenialsAreTerminal(t *testing.T) {
	for _, code := range []string{"ACCESS_DENIED", "PROTOCOL_ERROR"} {
		t.Run(code, func(t *testing.T) {
			listener := engineListener(t)
			_, done := runInBackground(t, func(ctx context.Context) error {
				return RunReconnectingSink(ctx, "audit", nil, testPolicy(), noEvent)
			})
			peer := acceptPeer(t, listener)
			peer.send(MsgTypeError, IpcResponse{
				CorrelationID: "__acton_connection_rejected__", Error: "full", ErrorCode: code,
			})
			peer.Close()
			if err := <-done; err == nil || !strings.Contains(err.Error(), code) {
				t.Fatalf("expected terminal %s, got %v", code, err)
			}
		})
	}
}

func TestReconnectCallbackErrorOrLocalCloseEndsRun(t *testing.T) {
	for _, closeLocal := range []bool{false, true} {
		t.Run(fmt.Sprint(closeLocal), func(t *testing.T) {
			listener := engineListener(t)
			failure := &ConnectionError{Msg: "application error"}
			_, done := runInBackground(t, func(ctx context.Context) error {
				return RunReconnectingSource(ctx, "sensor", testPolicy(), func(_ context.Context, source *EmergentSource) error {
					if closeLocal {
						return source.Close()
					}
					return failure
				})
			})
			peer := acceptPeer(t, listener)
			peer.ok(peer.receive(MsgTypeDiscover))
			if err := <-done; (closeLocal && err != nil) || (!closeLocal && !errors.Is(err, failure)) {
				t.Fatalf("local close=%v, got %v", closeLocal, err)
			}
		})
	}
}
