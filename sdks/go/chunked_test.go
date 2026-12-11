package emergent

import (
	"context"
	"encoding/json"
	"errors"
	"io"
	"net"
	"os"
	"slices"
	"testing"
	"time"
)

func TestStreamCases(t *testing.T) {
	raw, err := os.ReadFile("../stream_cases.json")
	if errors.Is(err, os.ErrNotExist) {
		if _, statErr := os.Stat("../../Cargo.toml"); errors.Is(statErr, os.ErrNotExist) {
			t.Skip("shared conformance cases require the Emergent workspace")
		}
	}
	if err != nil {
		t.Fatal(err)
	}
	var cases []struct {
		Name  string
		Steps []struct {
			At                time.Duration
			Stream, ID, Error string
			Index, Expected   uint64
			Foreign           bool
			Expect            []string
		}
	}
	if err = json.Unmarshal(raw, &cases); err != nil {
		t.Fatal(err)
	}
	for _, c := range cases {
		t.Run(c.Name, func(t *testing.T) {
			tracker := streamTracker{active: make(map[string]streamCursor), timeout: 100 * time.Millisecond}
			for _, step := range c.Steps {
				now := time.Time{}.Add(step.At * time.Millisecond)
				events, _ := tracker.expire(now, false)
				if step.Stream != "tick" {
					meta := map[string]any{"stream_id": step.ID, "stream": step.Stream, "index": step.Index}
					if step.Error != "" {
						meta["error"] = step.Error
					}
					msg, err := NewMessage("document.streamed")
					if err != nil {
						t.Fatal(err)
					}
					msg.WithMetadata(meta).WithCorrelationID("cor_01h455vb4pex5vsknk084sn02q")
					if step.Foreign {
						msg.WithSource("other")
					}
					events = append(events, tracker.receive(msg, now)...)
				}
				var kinds []string
				for _, event := range events {
					kinds = append(kinds, event.Kind)
					if event.StreamID != step.ID || event.Kind == "gap" && (event.Index != step.Index || event.Expected != step.Expected) || event.Kind == "end" && event.Error != step.Error {
						t.Fatalf("step %+v got %+v", step, event)
					}
				}
				if !slices.Equal(kinds, step.Expect) {
					t.Fatalf("step %+v got %v", step, kinds)
				}
			}
		})
	}
}

func TestStreamSubscriberIdleAndEOF(t *testing.T) {
	ctx, cancel := context.WithTimeout(context.Background(), time.Second)
	defer cancel()
	messages := newMessageStream(10, nil)
	sub, err := NewStreamSubscriber(messages, 5*time.Millisecond)
	if err != nil {
		t.Fatal(err)
	}
	for _, id := range []string{"str_a", "str_b"} {
		msg, err := NewMessage("document.streamed")
		if err != nil {
			t.Fatal(err)
		}
		messages.push(msg.WithMetadata(map[string]any{"stream_id": id, "stream": "start", "index": uint8(0)}).WithCorrelationID("cor_test"))
		if event, err := sub.Next(ctx); err != nil || event.Kind != "start" {
			t.Fatal(event, err)
		}
		if id == "str_a" {
			if event, err := sub.Next(ctx); err != nil || event.Kind != "timeout" {
				t.Fatal(event, err)
			}
		}
	}
	messages.Close()
	if event, err := sub.Next(ctx); err != nil || event.Error != "interrupted" {
		t.Fatal(event, err)
	}
	if _, err := sub.Next(ctx); !errors.Is(err, io.EOF) {
		t.Fatal(err)
	}
}

func TestChunkedDelivery(t *testing.T) {
	engine := startTestEngine(t)
	opts := &ConnectOptions{SocketPath: engine.socketPath}
	ctx, cancel := context.WithTimeout(context.Background(), 5*time.Second)
	defer cancel()
	sink, err := ConnectSink("reader", opts)
	if err != nil {
		t.Fatal(err)
	}
	defer sink.Close()
	messages, err := sink.Subscribe(ctx, []string{"document.streamed"})
	if err != nil {
		t.Fatal(err)
	}
	sub, err := NewStreamSubscriber(messages, time.Second)
	if err != nil {
		t.Fatal(err)
	}
	writer, err := ConnectHandler("writer", opts)
	if err != nil {
		t.Fatal(err)
	}
	defer writer.Close()
	parent := causeMessage(t).WithCorrelationID(generateCorrelationID("cor"))
	for _, interrupted := range []bool{false, true} {
		out, err := writer.OpenStream("document.streamed", parent)
		if err != nil {
			t.Fatal(err)
		}
		if err = out.Chunk("part"); err != nil {
			t.Fatal(err)
		}
		if interrupted {
			err = writer.Close()
		} else {
			err = out.Close()
		}
		if err != nil {
			t.Fatal(err)
		}
		if err = out.Chunk(42); !errors.Is(err, io.ErrClosedPipe) {
			t.Fatal(err)
		}
		ids := make(map[MessageId]bool)
		for i, kind := range []string{"start", "chunk", "end"} {
			event, err := sub.Next(ctx)
			if err != nil || event.Kind != kind || event.Index != uint64(i) || event.StreamID != out.StreamID() || event.Message == nil {
				t.Fatalf("interrupted=%v expected=%s got %+v %v", interrupted, kind, event, err)
			}
			msg := event.Message
			if ids[msg.ID] || msg.CorrelationID != parent.CorrelationID || msg.CausationID != string(parent.ID) || (event.Error != "") != (interrupted && i == 2) {
				t.Fatalf("unexpected frame %+v %+v", event, msg)
			}
			ids[msg.ID] = true
		}
	}
}

func TestStreamLostTerminalReply(t *testing.T) {
	c, _ := unitClient(t)
	c.timeout = 100 * time.Millisecond
	conn, peer := net.Pipe()
	c.conn = conn
	close(c.readDone) // Drain the wire without sending any replies.
	defer c.close()
	defer peer.Close()
	go func() { _, _ = io.Copy(io.Discard, peer) }()
	source := &EmergentSource{baseClient: c}
	out, err := source.OpenStream("tests.output", nil)
	if err != nil {
		t.Fatal(err)
	}
	var timeout *TimeoutError
	if err = out.Close(); !errors.As(err, &timeout) {
		t.Fatalf("want missing reply, got %v", err)
	}
	if err = out.Chunk("late"); !errors.Is(err, io.ErrClosedPipe) {
		t.Fatalf("accepted late frame: %v", err)
	}
	if err = out.Interrupt("abandoned"); err != nil {
		t.Fatalf("retried a terminal frame: %v", err)
	}
}
