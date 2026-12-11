package emergent

import (
	"context"
	"errors"
	"fmt"
	"strings"
	"testing"
	"time"
)

func TestPublishStatsBurst(t *testing.T) {
	c, logs := unitClient(t)
	handler := &EmergentHandler{baseClient: c}
	ctx := context.Background()
	before := handler.PublishStats()
	for i := 0; i < 500; i++ {
		id := fmt.Sprintf("pub_%d", i)
		if err := c.watchPublish(ctx, id, "burst.tick"); err != nil {
			t.Fatal(err)
		}
		if i < 50 {
			// A response can beat the writer back from the socket.
			feedFrames(c, mustEncode(t, MsgTypeResponse, map[string]any{"correlation_id": id, "success": true}))
			c.finishWrite(id, nil)
		} else {
			c.finishWrite(id, nil)
			feedFrames(c, mustEncode(t, MsgTypeError, map[string]any{"correlation_id": id, "success": false, "error_code": "RATE_LIMITED", "error": "too fast"}))
		}
	}
	if before != (PublishStats{}) || handler.PublishStats() != (PublishStats{Accepted: 50, Rejected: 450}) {
		t.Fatal(handler.PublishStats())
	}
	c.mu.Lock()
	defer c.mu.Unlock()
	if strings.Count(logs.String(), "WARN") != 1 {
		t.Fatalf("expected just the first warning: %s", logs)
	}
	c.stopPublishWatch()
	for _, part := range []string{"rejections=1 ", "rejections=449 ", "message_type=burst.tick", "RATE_LIMITED", "too fast"} {
		if !strings.Contains(logs.String(), part) {
			t.Errorf("missing %q in %s", part, logs)
		}
	}
	if strings.Contains(logs.String(), "ERROR") || strings.Count(logs.String(), "WARN") != 2 {
		t.Fatal(logs)
	}
}

func TestPublishStatsUnansweredAndFailedWrites(t *testing.T) {
	c, _ := unitClient(t)
	c.timeout = 20 * time.Millisecond
	for _, id := range []string{"expired", "failed"} {
		if err := c.watchPublish(context.Background(), id, "test.tick"); err != nil {
			t.Fatal(err)
		}
	}
	c.finishWrite("failed", errors.New("write failed"))
	c.finishWrite("expired", nil)
	deadline := time.Now().Add(time.Second)
	for c.publishStats().Unanswered == 0 && time.Now().Before(deadline) {
		time.Sleep(time.Millisecond)
	}
	if c.publishStats().Unanswered != 1 {
		t.Fatal("missing timeout")
	}
	feedFrames(c, mustEncode(t, MsgTypeResponse, map[string]any{"correlation_id": "expired", "success": true}))
	if err := c.watchPublish(context.Background(), "open", "test.tick"); err != nil {
		t.Fatal(err)
	}
	c.finishWrite("open", nil)
	c.engineClosedConnection()
	if got := c.publishStats(); got != (PublishStats{Unanswered: 2}) {
		t.Fatal(got)
	}
	if len(c.publishes.slots) != 0 {
		t.Fatal("pending slots leaked")
	}
}

func TestPublishStatsWithEngine(t *testing.T) {
	engine := startTestEngine(t)
	src, err := ConnectSource("stats_source", &ConnectOptions{SocketPath: engine.socketPath})
	if err != nil {
		t.Fatal(err)
	}
	defer src.Close()
	msg := causeMessage(t)
	if err := src.PublishAck(context.Background(), msg); err != nil {
		t.Fatal(err)
	}
	for i := 0; i < 500; i++ {
		if err := src.Publish(msg); err != nil {
			t.Fatal(err)
		}
	}
	deadline := time.Now().Add(5 * time.Second)
	for time.Now().Before(deadline) {
		stats := src.PublishStats()
		if stats.Accepted+stats.Rejected == 500 {
			if stats.Accepted == 0 || stats.Rejected == 0 || stats.Unanswered != 0 {
				t.Fatalf("expected both outcomes, got %+v", stats)
			}
			t.Logf("500 publishes: %+v", stats)
			return
		}
		time.Sleep(time.Millisecond)
	}
	t.Fatal(src.PublishStats())
}
