package emergent

import (
	"context"
	"errors"
	"io"
	"runtime"
	"strings"
	"sync"
	"time"
)

// StreamPublisher sends ordered frames on one topic. Close it to signal success,
// or defer Interrupt to signal early returns. Both terminal methods are idempotent.
type StreamPublisher struct{ state *publisherState }

// Keep only the state on the client so dropping the handle can end the stream.
type publisherState struct {
	client                        *baseClient
	topic, id, correlation, cause string
	mu                            sync.Mutex
	index                         uint64
	closed                        bool
}

// OpenStream starts incremental delivery, optionally inheriting a parent trace.
func (s *EmergentSource) OpenStream(topic string, parent *EmergentMessage) (*StreamPublisher, error) {
	return s.openStream(topic, parent)
}

// OpenStream starts incremental delivery, optionally inheriting a parent trace.
func (h *EmergentHandler) OpenStream(topic string, parent *EmergentMessage) (*StreamPublisher, error) {
	return h.openStream(topic, parent)
}

func (c *baseClient) openStream(topic string, parent *EmergentMessage) (*StreamPublisher, error) {
	state := &publisherState{client: c, topic: topic, id: generateCorrelationID("str")}
	if parent != nil {
		state.correlation = parent.CorrelationID
		state.cause = string(parent.ID)
	}
	if state.correlation == "" {
		state.correlation = generateCorrelationID("cor")
	}
	state.mu.Lock()
	defer state.mu.Unlock()
	c.mu.Lock()
	if c.streamsClosing {
		c.mu.Unlock()
		return nil, io.ErrClosedPipe
	}
	if c.streams == nil {
		c.streams = make(map[*publisherState]struct{})
	}
	c.streams[state] = struct{}{}
	c.mu.Unlock()
	if err := state.send("start", map[string]any{}, ""); err != nil {
		state.detach()
		return nil, err
	}
	handle := &StreamPublisher{state: state}
	runtime.SetFinalizer(handle, func(p *StreamPublisher) { go p.state.shutdown() })
	return handle, nil
}

func (p *publisherState) detach() {
	p.closed = true
	p.client.mu.Lock()
	delete(p.client.streams, p)
	p.client.mu.Unlock()
}

// send serializes admission to the connection's bounded publish window.
// The caller holds p.mu so a failed write cannot reorder two frames.
func (p *publisherState) send(phase string, payload any, reason string) error {
	if p.closed {
		if phase == "end" {
			return nil
		}
		return io.ErrClosedPipe
	}
	if phase == "chunk" && p.index >= 1<<53-1 {
		return errors.New("stream index exhausted")
	}
	msg, err := NewMessage(p.topic)
	if err != nil {
		return err
	}
	meta := map[string]any{"stream_id": p.id, "index": p.index, "stream": phase}
	if reason != "" {
		meta["error"] = reason
	}
	msg.WithCorrelationID(p.correlation).WithCausationID(p.cause).WithMetadata(meta).WithPayload(payload)
	// Closing the socket immediately after writing can discard unread requests
	// at the server. Wait for the terminal frame's broker reply before teardown.
	if phase == "end" {
		defer p.detach()
		return p.client.publishInternalAck(context.Background(), msg)
	}
	if err := p.client.publishInternal(msg); err != nil {
		return err
	}
	p.index++
	return nil
}

func (p *publisherState) shutdown() {
	p.mu.Lock()
	defer p.mu.Unlock()
	_ = p.send("end", map[string]any{}, "interrupted")
}

func (c *baseClient) interruptStreams() {
	c.mu.Lock()
	c.streamsClosing = true
	states := make([]*publisherState, 0, len(c.streams))
	for s := range c.streams {
		states = append(states, s)
	}
	c.mu.Unlock()
	for _, state := range states {
		state.shutdown()
	}
}

// StreamID identifies all frames of this stream.
func (p *StreamPublisher) StreamID() string { return p.state.id }

// CorrelationID identifies the trace shared by all frames.
func (p *StreamPublisher) CorrelationID() string { return p.state.correlation }

// Chunk publishes one incremental payload.
func (p *StreamPublisher) Chunk(payload any) error {
	defer runtime.KeepAlive(p)
	p.state.mu.Lock()
	defer p.state.mu.Unlock()
	return p.state.send("chunk", payload, "")
}

// Close marks successful completion.
func (p *StreamPublisher) Close() error { return p.end("") }

// Interrupt marks incomplete output, even if reason is empty.
func (p *StreamPublisher) Interrupt(reason string) error {
	if strings.TrimSpace(reason) == "" {
		reason = "interrupted"
	}
	return p.end(reason)
}

func (p *StreamPublisher) end(reason string) error {
	defer runtime.KeepAlive(p)
	p.state.mu.Lock()
	defer p.state.mu.Unlock()
	return p.state.send("end", map[string]any{}, reason)
}

// StreamEvent is a start, chunk, end, gap or timeout. A gap's Index is
// the received index. Error is nonempty on an interrupted end.
type StreamEvent struct {
	Kind            string
	StreamID        string
	Index, Expected uint64
	Message         *EmergentMessage
	Error           string
}

type streamCursor struct {
	topic       MessageType
	source      PrimitiveName
	correlation string
	expected    uint64
	deadline    time.Time
}

type streamTracker struct {
	finished map[string]bool
	order    []string
	active   map[string]streamCursor
	timeout  time.Duration
}

func (t *streamTracker) finish(id string) {
	delete(t.active, id)
	if t.finished == nil {
		t.finished = make(map[string]bool)
	}
	t.finished[id] = true
	t.order = append(t.order, id)
	if len(t.order) > 1024 {
		delete(t.finished, t.order[0])
		t.order = t.order[1:]
	}
}

func streamIndex(value any) (uint64, bool) {
	i, ok := wireUint64(value)
	if !ok || i >= 1<<53 {
		return 0, false
	}
	switch v := value.(type) {
	case float64:
		return i, float64(i) == v
	case float32:
		return i, float32(i) == v
	}
	return i, true
}

func (t *streamTracker) receive(msg *EmergentMessage, now time.Time) []StreamEvent {
	meta, _ := msg.Metadata.(map[string]any)
	id, _ := meta["stream_id"].(string)
	phase, _ := meta["stream"].(string)
	index, valid := streamIndex(meta["index"])
	if !valid || t.finished[id] || !strings.HasPrefix(id, "str_") || len(id) <= 4 || msg.CorrelationID == "" ||
		(phase != "start" && phase != "chunk" && phase != "end") || (phase == "start") != (index == 0) {
		return nil
	}
	reason, _ := meta["error"].(string)
	if _, ok := meta["error"]; ok && (phase != "end" || reason == "") {
		return nil
	}
	cursor, exists := t.active[id]
	if exists && (cursor.source != msg.Source || cursor.topic != msg.MessageType || cursor.correlation != msg.CorrelationID || index < cursor.expected) {
		return nil
	}
	var events []StreamEvent
	if index > cursor.expected {
		events = append(events, StreamEvent{Kind: "gap", StreamID: id, Index: index, Expected: cursor.expected})
	}
	if phase == "end" {
		t.finish(id)
	} else {
		t.active[id] = streamCursor{msg.MessageType, msg.Source, msg.CorrelationID, index + 1, now.Add(t.timeout)}
	}
	return append(events, StreamEvent{Kind: phase, StreamID: id, Index: index, Message: msg, Error: reason})
}

func (t *streamTracker) expire(now time.Time, eof bool) ([]StreamEvent, time.Time) {
	var events []StreamEvent
	var next time.Time
	for id, cursor := range t.active {
		if eof || !cursor.deadline.After(now) {
			event := StreamEvent{Kind: "timeout", StreamID: id, Index: cursor.expected}
			if eof {
				event.Kind = "end"
				event.Error = "interrupted"
			}
			events = append(events, event)
			t.finish(id)
		} else if next.IsZero() || cursor.deadline.Before(next) {
			next = cursor.deadline
		}
	}
	return events, next
}

// StreamSubscriber is the sole reader of a MessageStream. It retains one
// cursor per active stream and no previously delivered payloads.
type StreamSubscriber struct {
	messages *MessageStream
	tracker  streamTracker
	pending  []StreamEvent
	eof      bool
}

// NewStreamSubscriber reports idle streams after the supplied positive duration.
func NewStreamSubscriber(messages *MessageStream, idleTimeout time.Duration) (*StreamSubscriber, error) {
	if idleTimeout <= 0 {
		return nil, errors.New("idle timeout must be positive")
	}
	return &StreamSubscriber{messages: messages, tracker: streamTracker{active: make(map[string]streamCursor), timeout: idleTimeout}}, nil
}

// Next reports gaps before their observed frames. It returns io.EOF after
// reporting interruption for each unfinished stream. Use one reader at a time.
func (s *StreamSubscriber) Next(ctx context.Context) (StreamEvent, error) {
	for len(s.pending) == 0 {
		if s.eof {
			return StreamEvent{}, io.EOF
		}
		events, deadline := s.tracker.expire(time.Now(), false)
		if len(events) > 0 {
			s.pending = events
			break
		}
		var timer *time.Timer
		var wake <-chan time.Time
		if !deadline.IsZero() {
			timer = time.NewTimer(time.Until(deadline))
			wake = timer.C
		}
		select {
		case <-ctx.Done():
			if timer != nil {
				timer.Stop()
			}
			return StreamEvent{}, ctx.Err()
		case <-wake:
			continue
		case msg, ok := <-s.messages.C():
			if timer != nil {
				timer.Stop()
			}
			if !ok {
				s.eof = true
				s.pending, _ = s.tracker.expire(time.Now(), true)
			} else {
				s.pending = s.tracker.receive(msg, time.Now())
			}
		}
	}
	event := s.pending[0]
	s.pending = s.pending[1:]
	return event, nil
}
