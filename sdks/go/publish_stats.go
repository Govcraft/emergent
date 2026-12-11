package emergent

import (
	"context"
	"time"
)

// PublishStats counts resolved fire-and-forget publishes on one connection.
// Accepted means admission to the broker mailbox. Unanswered means delivery
// is unknown. PublishAck and internal queries report their own outcomes.
type PublishStats struct {
	Accepted   uint64
	Rejected   uint64
	Unanswered uint64
}

// PublishStats returns a snapshot. Replies can arrive after Publish returns.
func (s *EmergentSource) PublishStats() PublishStats { return s.publishStats() }

// PublishStats returns a snapshot. Replies can arrive after Publish returns.
func (h *EmergentHandler) PublishStats() PublishStats { return h.publishStats() }

func (c *baseClient) publishStats() PublishStats {
	c.mu.Lock()
	defer c.mu.Unlock()
	return c.publishes.counts
}

const maxPendingPublishes = 1024

type trackedPublish struct {
	topic MessageType
	timer *time.Timer
}

// All state except the capacity semaphore is guarded by baseClient.mu.
// Keep only correlation IDs and topics, never the message payloads.
type publishWatch struct {
	counts      PublishStats
	pending     map[string]*trackedPublish
	slots       chan struct{}
	closed      bool
	lastWarning time.Time
	summary     *time.Timer
	held        uint64
	topic       MessageType
	reason      string
}

func newPublishWatch() publishWatch {
	return publishWatch{pending: make(map[string]*trackedPublish), slots: make(chan struct{}, maxPendingPublishes)}
}

// Register before Write: a fast peer can reply before Write returns.
func (c *baseClient) watchPublish(ctx context.Context, id string, topic MessageType) error {
	w := &c.publishes
	select {
	case w.slots <- struct{}{}:
	case <-ctx.Done():
		return context.Cause(ctx)
	}
	c.mu.Lock()
	defer c.mu.Unlock()
	if w.closed {
		<-w.slots
		return &ConnectionError{Msg: "connection closed"}
	}
	w.pending[id] = &trackedPublish{topic: topic}
	return nil
}

func (w *publishWatch) take(id string) *trackedPublish {
	p := w.pending[id]
	if p != nil {
		delete(w.pending, id)
		<-w.slots
		if p.timer != nil {
			p.timer.Stop()
		}
	}
	return p
}

func (c *baseClient) finishWrite(id string, err error) {
	c.mu.Lock()
	defer c.mu.Unlock()
	w := &c.publishes
	p := w.pending[id]
	if p == nil {
		return // already answered
	}
	if err != nil {
		w.take(id) // synchronous failure goes to the caller
		return
	}
	if w.closed {
		w.take(id)
		w.counts.Unanswered++
		return
	}
	p.timer = time.AfterFunc(min(c.timeout, 10*time.Second), func() {
		c.mu.Lock()
		defer c.mu.Unlock()
		if w.take(id) != nil {
			w.counts.Unanswered++
		}
	})
}

// Called under c.mu by the frame dispatcher.
func (c *baseClient) settlePublish(resp *IpcResponse) bool {
	w := &c.publishes
	p := w.take(resp.CorrelationID)
	if p == nil {
		return false
	}
	if resp.Success {
		w.counts.Accepted++
		return true
	}
	w.counts.Rejected++
	w.held++
	w.topic = p.topic
	w.reason = errorFrameText(resp.Body)
	if w.summary == nil {
		if delay := time.Until(w.lastWarning.Add(time.Second)); delay > 0 {
			w.summary = time.AfterFunc(delay, func() {
				c.mu.Lock()
				defer c.mu.Unlock()
				w.summary = nil
				c.reportRejections()
			})
		} else {
			c.reportRejections()
		}
	}
	return true
}

func (c *baseClient) reportRejections() {
	w := &c.publishes
	if w.held == 0 {
		return
	}
	c.logger.Warn("engine rejected published messages", "rejections", w.held, "message_type", w.topic, "reason", w.reason)
	w.held = 0
	w.lastWarning = time.Now()
}

// Called under c.mu on close or EOF. Writes still in progress settle when
// Write returns, so a transport failure never inflates the unanswered count.
func (c *baseClient) stopPublishWatch() {
	w := &c.publishes
	w.closed = true
	for id, p := range w.pending {
		if p.timer != nil {
			w.take(id)
			w.counts.Unanswered++
		}
	}
	if w.summary != nil {
		w.summary.Stop()
		w.summary = nil
	}
	c.reportRejections()
}
