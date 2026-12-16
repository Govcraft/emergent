package emergent

import (
	"context"
	"fmt"
	"io"
	"net"
	"os"
	"strings"
	"sync"
	"time"
)

const (
	defaultTimeout    = 30 * time.Second
	emergentSocketEnv = "EMERGENT_SOCKET"
	emergentNameEnv   = "EMERGENT_NAME"
	readBufferSize    = 65536
	channelBufferSize = 256
)

// GetSocketPath returns the engine socket path from the EMERGENT_SOCKET environment variable.
func GetSocketPath() (string, error) {
	path := os.Getenv(emergentSocketEnv)
	if path == "" {
		return "", &ConnectionError{
			Msg: "EMERGENT_SOCKET environment variable not set. Make sure the Emergent engine is running.",
		}
	}
	return path, nil
}

// SocketExists checks if a socket file exists at the given path.
func SocketExists(path string) bool {
	_, err := os.Stat(path)
	return err == nil
}

// pendingRequest tracks a request awaiting a response.
type pendingRequest struct {
	ch    chan ipcResponseResult
	timer *time.Timer
}

type ipcResponseResult struct {
	response *IpcResponse
	err      error
}

// pendingPubSubRequest tracks a pub/sub request awaiting a response.
type pendingPubSubRequest struct {
	ch    chan any
	timer *time.Timer
}

// baseClient provides shared connection logic for all primitive types.
type baseClient struct {
	name          string
	primitiveKind PrimitiveKind
	conn          net.Conn
	format        byte
	timeout       time.Duration
	logger        *Logger

	// mu guards the fields below it, including the three pending-request maps.
	mu                          sync.Mutex
	streams                     map[*publisherState]struct{}
	streamsClosing              bool
	disposed                    bool
	connectionLost              bool
	shutdownRequested           bool
	rejection                   *IpcResponse
	stopSession                 context.CancelFunc
	readBuffer                  []byte
	publishes                   publishWatch
	pendingRequests             map[string]*pendingRequest
	pendingTopologyRequests     map[string]*pendingPubSubRequest
	pendingSubscriptionRequests map[string]*pendingPubSubRequest
	messageStream               *MessageStream
	subscribedTypes             map[string]struct{}
	unwrapStdout                bool

	writerSlot chan struct{}
	readCancel context.CancelFunc
	readDone   chan struct{}
	// lost is closed when the engine closes the connection. close() leaves
	// it open.
	lost chan struct{}
}

// parseUnwrapFlag decides whether EMERGENT_UNWRAP_STDOUT switches stdout
// unwrapping on. Surrounding whitespace and letter case are ignored, and only
// "true" and "1" enable it, the same rule as the Rust, Python and TypeScript
// SDKs. Anything else, an unset variable included, leaves it off.
func parseUnwrapFlag(value string) bool {
	normalized := strings.TrimSpace(value)
	return strings.EqualFold(normalized, "true") || normalized == "1"
}

func newBaseClient(name string, kind PrimitiveKind, opts *ConnectOptions) *baseClient {
	timeout := defaultTimeout
	if opts != nil && opts.Timeout > 0 {
		timeout = opts.Timeout
	}

	autoUnwrap := parseUnwrapFlag(os.Getenv("EMERGENT_UNWRAP_STDOUT"))

	return &baseClient{
		name:                        name,
		primitiveKind:               kind,
		format:                      FormatMsgPack,
		timeout:                     timeout,
		logger:                      newLogger(name),
		publishes:                   newPublishWatch(),
		pendingRequests:             make(map[string]*pendingRequest),
		pendingTopologyRequests:     make(map[string]*pendingPubSubRequest),
		pendingSubscriptionRequests: make(map[string]*pendingPubSubRequest),
		subscribedTypes:             make(map[string]struct{}),
		unwrapStdout:                autoUnwrap,
		writerSlot:                  make(chan struct{}, 1),
		readDone:                    make(chan struct{}),
		lost:                        make(chan struct{}),
	}
}

func (c *baseClient) connect(opts *ConnectOptions) error {
	return c.connectContext(context.Background(), opts)
}

func (c *baseClient) connectContext(ctx context.Context, opts *ConnectOptions) error {
	c.mu.Lock()
	defer c.mu.Unlock()

	if c.disposed {
		return &DisposedError{ClientType: string(c.primitiveKind)}
	}
	if c.conn != nil {
		return nil // Already connected
	}

	var socketPath string
	if opts != nil && opts.SocketPath != "" {
		socketPath = opts.SocketPath
	} else {
		var err error
		socketPath, err = GetSocketPath()
		if err != nil {
			return err
		}
	}

	c.logger.Info("connecting to engine", "kind", c.primitiveKind, "path", socketPath)

	if !SocketExists(socketPath) {
		c.logger.Error("engine socket not found", "path", socketPath)
		return &SocketNotFoundError{Path: socketPath}
	}

	dialer := net.Dialer{Timeout: c.timeout}
	conn, err := dialer.DialContext(ctx, "unix", socketPath)
	if err != nil {
		c.logger.Error("failed to connect to engine", "error", err)
		return &ConnectionError{Msg: fmt.Sprintf("failed to connect to %s: %v", socketPath, err), Err: err}
	}

	c.conn = conn
	c.startReadLoop()

	c.logger.Info("connected to engine", "kind", c.primitiveKind)
	return nil
}

func (c *baseClient) subscribedTypesList() []string {
	c.mu.Lock()
	defer c.mu.Unlock()
	types := make([]string, 0, len(c.subscribedTypes))
	for t := range c.subscribedTypes {
		types = append(types, t)
	}
	return types
}

func (c *baseClient) subscribeInternal(ctx context.Context, messageTypes []string) (*MessageStream, error) {
	c.mu.Lock()
	if c.disposed {
		c.mu.Unlock()
		return nil, &DisposedError{ClientType: string(c.primitiveKind)}
	}
	if c.conn == nil {
		c.mu.Unlock()
		return nil, &ConnectionError{Msg: "not connected"}
	}
	c.mu.Unlock()

	// Split before anything is sent, so a topic that could never match, such
	// as "system.*.error", is reported here instead of subscribing to silence.
	exactTypes, patterns, err := PartitionTopics(messageTypes)
	if err != nil {
		return nil, err
	}

	c.logger.Info("subscribing to message types", "types", exactTypes, "patterns", patterns)

	correlationID := generateCorrelationID("sub")

	// The callback forgets the stream only while it is still the registered
	// one. A stream detached by the read loop is closed after c.mu is released,
	// and by then a new subscription may have taken its place.
	var stream *MessageStream
	stream = newMessageStream(channelBufferSize, func() {
		c.mu.Lock()
		if c.messageStream == stream {
			c.messageStream = nil
		}
		c.mu.Unlock()
	})

	c.mu.Lock()
	replaced := c.messageStream
	c.messageStream = stream
	c.mu.Unlock()

	// A client feeds one stream. Nothing would ever end the earlier one once
	// it is unregistered, so it ends here and a range over it stops. Closed
	// after c.mu is released, because its onClose callback takes c.mu.
	closeStream(replaced)

	// Add system.shutdown to subscriptions (SDK handles internally)
	allTypes := make([]string, len(exactTypes))
	copy(allTypes, exactTypes)
	hasShutdown := false
	for _, t := range allTypes {
		if t == "system.shutdown" {
			hasShutdown = true
			break
		}
	}
	if !hasShutdown {
		allTypes = append(allTypes, "system.shutdown")
	}

	resp, err := c.sendRequest(ctx, MsgTypeSubscribe, &IpcSubscribeRequest{
		CorrelationID: correlationID,
		MessageTypes:  allTypes,
	}, correlationID)
	if err != nil {
		stream.Close()
		return nil, &SubscriptionError{Msg: err.Error(), MessageTypes: messageTypes, Err: err}
	}
	if !resp.Success {
		stream.Close()
		errMsg := resp.Error
		if errMsg == "" {
			errMsg = "subscription failed"
		}
		c.logger.Error("subscription failed", "types", messageTypes, "error", errMsg)
		return nil, &SubscriptionError{Msg: errMsg, MessageTypes: messageTypes}
	}

	if len(patterns) > 0 {
		// Patterns travel on their own request because the engine keeps a
		// separate index for them. A connection matching a message through both
		// indexes still receives one copy.
		patternCorrelationID := generateCorrelationID("psub")
		patternResp, patternErr := c.sendRequest(ctx, MsgTypeSubscribePatterns, &IpcPatternSubscribeRequest{
			CorrelationID: patternCorrelationID,
			Patterns:      patterns,
		}, patternCorrelationID)
		if patternErr != nil {
			stream.Close()
			return nil, &SubscriptionError{Msg: patternErr.Error(), MessageTypes: patterns, Err: patternErr}
		}
		if !patternResp.Success {
			stream.Close()
			errMsg := patternResp.Error
			if errMsg == "" {
				errMsg = "pattern subscription failed"
			}
			c.logger.Error("pattern subscription failed", "patterns", patterns, "error", errMsg)
			return nil, &SubscriptionError{Msg: errMsg, MessageTypes: patterns}
		}
	}

	// Track subscribed types (exclude internal system.shutdown)
	c.mu.Lock()
	for _, t := range messageTypes {
		if t != "system.shutdown" {
			c.subscribedTypes[t] = struct{}{}
		}
	}
	c.mu.Unlock()

	c.logger.Info("subscribed to message types", "types", messageTypes)
	return stream, nil
}

func (c *baseClient) unsubscribeInternal(ctx context.Context, messageTypes []string) error {
	c.mu.Lock()
	if c.disposed {
		c.mu.Unlock()
		return &DisposedError{ClientType: string(c.primitiveKind)}
	}
	if c.conn == nil {
		c.mu.Unlock()
		return &ConnectionError{Msg: "not connected"}
	}
	c.mu.Unlock()

	c.logger.Debug("unsubscribing from message types", "types", messageTypes)

	exactTypes, patterns, partitionErr := PartitionTopics(messageTypes)
	if partitionErr != nil {
		return partitionErr
	}

	correlationID := generateCorrelationID("sub")
	resp, err := c.sendRequest(ctx, MsgTypeUnsubscribe, &IpcSubscribeRequest{
		CorrelationID: correlationID,
		MessageTypes:  exactTypes,
	}, correlationID)
	if err != nil {
		c.logger.Warn("unsubscribe failed", "types", exactTypes, "error", err)
		return nil // Best effort
	}
	if !resp.Success {
		c.logger.Warn("unsubscribe failed", "types", exactTypes, "error", resp.Error)
	}

	if len(patterns) > 0 {
		patternCorrelationID := generateCorrelationID("punsub")
		patternResp, patternErr := c.sendRequest(ctx, MsgTypeUnsubscribePatterns, &IpcPatternSubscribeRequest{
			CorrelationID: patternCorrelationID,
			Patterns:      patterns,
		}, patternCorrelationID)
		if patternErr != nil {
			c.logger.Warn("pattern unsubscribe failed", "patterns", patterns, "error", patternErr)
		} else if !patternResp.Success {
			c.logger.Warn("pattern unsubscribe failed", "patterns", patterns, "error", patternResp.Error)
		}
	}

	c.mu.Lock()
	for _, t := range messageTypes {
		delete(c.subscribedTypes, t)
	}
	c.mu.Unlock()

	return nil
}

// connState is the snapshot of baseClient that decides whether a write may go
// ahead.
type connState struct {
	disposed bool
	conn     net.Conn
	kind     PrimitiveKind
}

// usableConn returns the connection to write through, or the error a caller
// gets when the client is closed or was never connected. It is pure, so the
// decision is tested without a socket.
func usableConn(state connState) (net.Conn, error) {
	if state.disposed {
		return nil, &DisposedError{ClientType: string(state.kind)}
	}
	if state.conn == nil {
		return nil, &ConnectionError{Msg: "not connected"}
	}
	return state.conn, nil
}

// activeConn must be called with c.mu held. Writers keep the returned
// connection in a local: close() sets c.conn to nil under c.mu, so reading
// c.conn again without the lock is a data race and can yield nil.
func (c *baseClient) activeConn() (net.Conn, error) {
	return usableConn(connState{disposed: c.disposed, conn: c.conn, kind: c.primitiveKind})
}

// requestDeadline gives the pending entry and the socket writer one timer.
// The response handler stops it as soon as the matching frame arrives.
func (c *baseClient) requestDeadline(parent context.Context, message string) (context.Context, context.CancelFunc, *time.Timer) {
	ctx, cancel := context.WithCancelCause(parent)
	timer := time.AfterFunc(c.timeout, func() { cancel(&TimeoutError{Msg: message, Dur: c.timeout}) })
	return ctx, func() { timer.Stop(); cancel(nil) }, timer
}

// One writer owns the frame and its deadline. Waiting for that slot consumes
// the same budget as writing the frame and waiting for the response.
func (c *baseClient) writeFrame(ctx context.Context, conn net.Conn, frame []byte) error {
	select {
	case <-ctx.Done():
		return context.Cause(ctx)
	case c.writerSlot <- struct{}{}:
	}
	defer func() { <-c.writerSlot }()
	if err := context.Cause(ctx); err != nil {
		return err
	}

	// Interrupt an in-progress write on either cancellation or deadline. Wait
	// for the hook before clearing the deadline and handing off the socket.
	interrupted := make(chan struct{})
	stop := context.AfterFunc(ctx, func() {
		if err := conn.SetWriteDeadline(time.Now()); err != nil {
			_ = conn.Close()
		}
		close(interrupted)
	})
	n, err := conn.Write(frame)
	if !stop() {
		<-interrupted
		if resetErr := conn.SetWriteDeadline(time.Time{}); resetErr != nil {
			_ = conn.Close()
		}
	}
	if n > 0 && n < len(frame) {
		// No later frame can repair a truncated length-prefixed frame.
		_ = conn.Close()
		if err == nil {
			err = io.ErrShortWrite
		}
	}
	if err != nil && ctx.Err() != nil {
		return context.Cause(ctx)
	}
	return err
}

func (c *baseClient) publishInternal(message *EmergentMessage) error {
	ctx, cancel := context.WithTimeoutCause(context.Background(), c.timeout, &TimeoutError{Msg: "publish timed out", Dur: c.timeout})
	defer cancel()
	return c.publishWithContext(ctx, message, true)
}

func (c *baseClient) publishWithContext(ctx context.Context, message *EmergentMessage, track bool) error {
	c.mu.Lock()
	conn, err := c.activeConn()
	c.mu.Unlock()
	if err != nil {
		return err
	}

	// Set source to this client's name
	wireMsg := message.ToWire()
	wireMsg["source"] = c.name

	// Wrap in IPC envelope (fire-and-forget)
	envelope := &IpcEnvelope{
		CorrelationID: generateCorrelationID("pub"),
		Target:        "message_broker",
		MessageType:   "EmergentMessage",
		Payload:       map[string]any{"inner": wireMsg},
		ExpectsReply:  false,
	}

	frame, err := EncodeFrame(MsgTypeRequest, envelope, c.format)
	if err != nil {
		return &PublishError{Msg: fmt.Sprintf("encode error: %v", err), MessageType: string(message.MessageType), Err: err}
	}

	if track {
		if err = c.watchPublish(ctx, envelope.CorrelationID, message.MessageType); err != nil {
			return &PublishError{Msg: err.Error(), MessageType: string(message.MessageType), Err: err}
		}
	}
	err = c.writeFrame(ctx, conn, frame)
	if track {
		c.finishWrite(envelope.CorrelationID, err)
	}
	if err != nil {
		c.logger.Error("failed to publish message", "message_type", message.MessageType, "error", err)
		return &PublishError{Msg: err.Error(), MessageType: string(message.MessageType), Err: err}
	}

	c.logger.Debug("published message", "message_type", message.MessageType, "id", message.ID)
	return nil
}

func (c *baseClient) publishInternalAck(ctx context.Context, message *EmergentMessage) error {
	c.mu.Lock()
	if c.disposed {
		c.mu.Unlock()
		return &DisposedError{ClientType: string(c.primitiveKind)}
	}
	if c.conn == nil {
		c.mu.Unlock()
		return &ConnectionError{Msg: "not connected"}
	}
	c.mu.Unlock()

	wireMsg := message.ToWire()
	wireMsg["source"] = c.name

	correlationID := generateCorrelationID("pub")
	envelope := &IpcEnvelope{
		CorrelationID: correlationID,
		Target:        "message_broker",
		MessageType:   "EmergentMessage",
		Payload:       map[string]any{"inner": wireMsg},
		ExpectsReply:  true,
	}

	resp, err := c.sendRequest(ctx, MsgTypeRequest, envelope, correlationID)
	if err != nil {
		c.logger.Error("publish_ack failed", "message_type", message.MessageType, "error", err)
		return &PublishError{Msg: fmt.Sprintf("publish_ack failed: %v", err), MessageType: string(message.MessageType), Err: err}
	}
	if !resp.Success {
		errMsg := resp.Error
		if errMsg == "" {
			errMsg = "broker returned error"
		}
		return &PublishError{Msg: errMsg, MessageType: string(message.MessageType)}
	}

	c.logger.Debug("publish_ack succeeded", "message_type", message.MessageType, "id", message.ID)
	return nil
}

func (c *baseClient) discoverInternal(ctx context.Context) (*DiscoveryInfo, error) {
	c.mu.Lock()
	if c.disposed {
		c.mu.Unlock()
		return nil, &DisposedError{ClientType: string(c.primitiveKind)}
	}
	if c.conn == nil {
		c.mu.Unlock()
		return nil, &ConnectionError{Msg: "not connected"}
	}
	c.mu.Unlock()

	c.logger.Debug("sending discovery request")

	correlationID := generateCorrelationID("req")

	resp, err := c.sendRequest(ctx, MsgTypeDiscover, &IpcDiscoverRequest{
		CorrelationID:       correlationID,
		IncludeActors:       true,
		IncludeMessageTypes: true,
	}, correlationID)
	if err != nil {
		return nil, &DiscoveryError{Msg: err.Error(), Err: err}
	}
	if !resp.Success {
		errMsg := resp.Error
		if errMsg == "" {
			errMsg = "discovery failed"
		}
		return nil, &DiscoveryError{Msg: errMsg}
	}

	// The engine answers with actors and message_types at the top level of
	// the response body, not under payload.
	info := discoveryInfoFromBody(resp.Body)

	c.logger.Debug("discovery complete", "message_types", len(info.MessageTypes), "primitives", len(info.Primitives))
	return info, nil
}

func (c *baseClient) getMySubscriptionsInternal(ctx context.Context) ([]string, error) {
	c.mu.Lock()
	if c.disposed {
		c.mu.Unlock()
		return nil, &DisposedError{ClientType: string(c.primitiveKind)}
	}
	if c.conn == nil {
		c.mu.Unlock()
		return nil, &ConnectionError{Msg: "not connected"}
	}
	c.mu.Unlock()

	c.logger.Debug("querying configured subscriptions")

	correlationID := generateCorrelationID("cor")

	// Subscribe to response type first
	subCorrelationID := generateCorrelationID("sub")
	subResp, err := c.sendRequest(ctx, MsgTypeSubscribe, &IpcSubscribeRequest{
		CorrelationID: subCorrelationID,
		MessageTypes:  []string{"system.response.subscriptions"},
	}, subCorrelationID)
	if err != nil {
		// A cancelled context is reported as itself, so callers can match it
		// with errors.Is.
		if ctxErr := ctx.Err(); ctxErr != nil {
			return nil, ctxErr
		}
		return nil, &ConnectionError{Msg: fmt.Sprintf("failed to subscribe to response type: %v", err), Err: err}
	}
	if !subResp.Success {
		return nil, &ConnectionError{Msg: subResp.Error}
	}

	// Create channel to wait for response
	resultCh := make(chan any, 1)
	requestCtx, cancel, timer := c.requestDeadline(ctx, "GetSubscriptions request timed out")
	defer cancel()

	c.mu.Lock()
	c.pendingSubscriptionRequests[correlationID] = &pendingPubSubRequest{ch: resultCh, timer: timer}
	c.mu.Unlock()

	// Publish request message
	reqMsg, err := NewMessage("system.request.subscriptions")
	if err != nil {
		timer.Stop()
		c.mu.Lock()
		delete(c.pendingSubscriptionRequests, correlationID)
		c.mu.Unlock()
		return nil, err
	}
	reqMsg.WithCorrelationID(correlationID).WithPayload(map[string]any{"name": c.name})
	if pubErr := c.publishWithContext(requestCtx, reqMsg, false); pubErr != nil {
		timer.Stop()
		c.mu.Lock()
		delete(c.pendingSubscriptionRequests, correlationID)
		c.mu.Unlock()
		return nil, pubErr
	}

	// Wait for the response, the request timer, or the caller's context
	result, err := awaitPubSubResult(requestCtx, resultCh, timer, func() {
		c.mu.Lock()
		delete(c.pendingSubscriptionRequests, correlationID)
		c.mu.Unlock()
	})
	if err != nil {
		return nil, err
	}

	switch v := result.(type) {
	case []string:
		c.logger.Info("received configured subscriptions", "types", v)
		return v, nil
	case error:
		return nil, v
	default:
		return nil, &ConnectionError{Msg: "unexpected response type"}
	}
}

func (c *baseClient) getTopologyInternal(ctx context.Context) (*TopologyState, error) {
	c.mu.Lock()
	if c.disposed {
		c.mu.Unlock()
		return nil, &DisposedError{ClientType: string(c.primitiveKind)}
	}
	if c.conn == nil {
		c.mu.Unlock()
		return nil, &ConnectionError{Msg: "not connected"}
	}
	c.mu.Unlock()

	c.logger.Debug("querying topology")

	correlationID := generateCorrelationID("cor")

	// Subscribe to response type first
	subCorrelationID := generateCorrelationID("sub")
	subResp, err := c.sendRequest(ctx, MsgTypeSubscribe, &IpcSubscribeRequest{
		CorrelationID: subCorrelationID,
		MessageTypes:  []string{"system.response.topology"},
	}, subCorrelationID)
	if err != nil {
		// A cancelled context is reported as itself, so callers can match it
		// with errors.Is.
		if ctxErr := ctx.Err(); ctxErr != nil {
			return nil, ctxErr
		}
		return nil, &ConnectionError{Msg: fmt.Sprintf("failed to subscribe to response type: %v", err), Err: err}
	}
	if !subResp.Success {
		return nil, &ConnectionError{Msg: subResp.Error}
	}

	// Create channel to wait for response
	resultCh := make(chan any, 1)
	requestCtx, cancel, timer := c.requestDeadline(ctx, "GetTopology request timed out")
	defer cancel()

	c.mu.Lock()
	c.pendingTopologyRequests[correlationID] = &pendingPubSubRequest{ch: resultCh, timer: timer}
	c.mu.Unlock()

	// Publish request message
	reqMsg, err := NewMessage("system.request.topology")
	if err != nil {
		timer.Stop()
		c.mu.Lock()
		delete(c.pendingTopologyRequests, correlationID)
		c.mu.Unlock()
		return nil, err
	}
	reqMsg.WithCorrelationID(correlationID).WithPayload(map[string]any{})
	if pubErr := c.publishWithContext(requestCtx, reqMsg, false); pubErr != nil {
		timer.Stop()
		c.mu.Lock()
		delete(c.pendingTopologyRequests, correlationID)
		c.mu.Unlock()
		return nil, pubErr
	}

	// Wait for the response, the request timer, or the caller's context
	result, err := awaitPubSubResult(requestCtx, resultCh, timer, func() {
		c.mu.Lock()
		delete(c.pendingTopologyRequests, correlationID)
		c.mu.Unlock()
	})
	if err != nil {
		return nil, err
	}

	switch v := result.(type) {
	case *TopologyState:
		c.logger.Debug("received topology", "primitive_count", len(v.Primitives))
		return v, nil
	case error:
		return nil, v
	default:
		return nil, &ConnectionError{Msg: "unexpected response type"}
	}
}

// The same context covers the write and the reply. Its cause distinguishes
// the SDK timeout from cancellation by the caller.
func awaitPubSubResult(ctx context.Context, resultCh <-chan any, timer *time.Timer, forget func()) (any, error) {
	select {
	case <-ctx.Done():
		timer.Stop()
		forget()
		return nil, context.Cause(ctx)
	case result := <-resultCh:
		timer.Stop()
		return result, nil
	}
}

func (c *baseClient) close() error {
	c.interruptStreams()
	c.mu.Lock()
	if c.disposed {
		c.mu.Unlock()
		return nil
	}

	c.logger.Info("disconnecting from engine", "kind", c.primitiveKind)

	// Cancel read loop
	if c.readCancel != nil {
		c.readCancel()
	}

	// Detach the stream under the lock and close it after unlocking, to
	// avoid deadlock with the stream's onClose callback.
	stream := c.detachStream()

	// Close connection
	if c.conn != nil {
		c.conn.Close()
		c.conn = nil
	}

	c.failPending(&ConnectionError{Msg: "connection closed"})

	c.subscribedTypes = make(map[string]struct{})
	c.disposed = true
	if c.stopSession != nil {
		c.stopSession()
	}
	c.mu.Unlock()

	// Close message stream outside lock to avoid deadlock with onClose callback
	closeStream(stream)

	// Wait for read loop to finish
	select {
	case <-c.readDone:
	case <-time.After(2 * time.Second):
	}

	c.logger.Info("disconnected from engine")
	c.logger.Close()
	return nil
}

func (c *baseClient) startReadLoop() {
	ctx, cancel := context.WithCancel(context.Background())
	c.readCancel = cancel

	go c.readLoop(ctx)
}

func (c *baseClient) readLoop(ctx context.Context) {
	defer close(c.readDone)

	c.logger.Debug("read loop started")
	buf := make([]byte, readBufferSize)

	for {
		select {
		case <-ctx.Done():
			return
		default:
		}

		// Set a read deadline so we can check context cancellation
		c.mu.Lock()
		conn := c.conn
		c.mu.Unlock()
		if conn == nil {
			return
		}

		if err := conn.SetReadDeadline(time.Now().Add(500 * time.Millisecond)); err != nil {
			return
		}

		n, err := conn.Read(buf)
		if err != nil {
			if netErr, ok := err.(net.Error); ok && netErr.Timeout() {
				continue // Read deadline expired, check context
			}
			if ctx.Err() != nil {
				return // Context cancelled
			}
			c.logger.Info("connection closed (EOF)")
			c.engineClosedConnection()
			return
		}

		c.mu.Lock()
		c.readBuffer = append(c.readBuffer, buf[:n]...)
		c.mu.Unlock()

		c.processFrames()
	}
}

// engineClosedConnection settles a connection that ended without close()
// being called. Only the read loop calls it, once, on its way out.
//
// The message stream is detached under c.mu and closed unlocked: Close runs
// the onClose callback, which takes c.mu. Requests still in flight can never
// be answered now, so they fail here instead of each waiting out its timer.
// Closing c.lost comes last, so whoever waits on it finds everything settled.
func (c *baseClient) engineClosedConnection() {
	c.mu.Lock()
	c.connectionLost = true
	// EOF can be a half-close. Release any blocked writer before failPending
	// stops its timer.
	if c.conn != nil {
		_ = c.conn.Close()
	}
	stream := c.detachStream()
	c.failPending(&ConnectionError{Msg: "connection closed"})
	if c.stopSession != nil {
		c.stopSession()
	}
	c.mu.Unlock()
	closeStream(stream)
	close(c.lost)
}

// failPending settles every in-flight request with err and forgets it. Must
// be called with c.mu held. Each result channel is buffered for one value and
// the send never blocks, so a request that was already answered is left alone.
func (c *baseClient) failPending(err error) {
	c.stopPublishWatch()
	for id, pending := range c.pendingRequests {
		if pending.timer != nil {
			pending.timer.Stop()
		}
		select {
		case pending.ch <- ipcResponseResult{err: err}:
		default:
		}
		delete(c.pendingRequests, id)
	}

	for _, lookups := range []map[string]*pendingPubSubRequest{
		c.pendingTopologyRequests,
		c.pendingSubscriptionRequests,
	} {
		for id, pending := range lookups {
			if pending.timer != nil {
				pending.timer.Stop()
			}
			select {
			case pending.ch <- err:
			default:
			}
			delete(lookups, id)
		}
	}
}

// detachStream unregisters the message stream and returns it, or nil when
// there is none. Must be called with c.mu held. The caller closes the returned
// stream with closeStream after releasing c.mu.
func (c *baseClient) detachStream() *MessageStream {
	stream := c.messageStream
	c.messageStream = nil
	return stream
}

// closeStream closes a detached stream. Must be called without c.mu held:
// MessageStream.Close runs the onClose callback, which takes c.mu, and
// sync.Mutex is not reentrant.
func closeStream(stream *MessageStream) {
	if stream != nil {
		stream.Close()
	}
}

// processFrames dispatches every complete frame in the read buffer, then
// closes the stream a system.shutdown detached, now that c.mu is released.
func (c *baseClient) processFrames() {
	closeStream(c.dispatchFrames())
}

// dispatchFrames decodes every complete frame in the read buffer and dispatches
// it. It holds c.mu for the whole pass, so handleFrame and every handler below
// it run with c.mu held. That lock is what serializes the read loop's access
// to the pending-request maps against callers and request timers.
//
// It returns the stream a handler detached, if any, for the caller to close
// once c.mu is released. At most one stream can be detached in a pass, because
// nothing can register a new one while c.mu is held.
func (c *baseClient) dispatchFrames() *MessageStream {
	c.mu.Lock()
	defer c.mu.Unlock()

	var detached *MessageStream
	for len(c.readBuffer) >= HeaderSize {
		step := nextFrame(c.readBuffer)
		switch step.kind {
		case frameIncomplete:
			return detached // Not enough data
		case frameBadFraming:
			// Nothing says where the next frame starts, so drop what is buffered.
			c.logger.Error("protocol error while processing frame", "error", step.reason)
			c.readBuffer = c.readBuffer[:0] // Reset buffer
			return detached
		case frameBadBody:
			c.logger.Warn("skipping frame with malformed body",
				"msg_type", fmt.Sprintf("0x%02x", step.msgType), "error", step.reason)
			c.readBuffer = c.readBuffer[step.bytesConsumed:]
		case frameDecoded:
			c.readBuffer = c.readBuffer[step.frame.BytesConsumed:]
			if stream := c.handleFrame(step.frame.MsgType, step.frame.Payload); stream != nil {
				detached = stream
			}
		}
	}
	return detached
}

// handleFrame dispatches one frame. It returns the stream the frame detached,
// if any, which must be closed only after c.mu is released.
func (c *baseClient) handleFrame(msgType byte, payload any) *MessageStream {
	// Must be called with c.mu held. The handlers it dispatches to inherit the
	// lock and must not take c.mu themselves: sync.Mutex is not reentrant, so
	// locking again would deadlock the read loop. For the same reason they must
	// not close a MessageStream, whose onClose callback takes c.mu.
	switch msgType {
	case MsgTypeResponse, MsgTypeError:
		// The engine picks the frame type from the response's success field,
		// so a failed request arrives as ERROR with the same body.
		c.handleResponse(msgType, payload)
	case MsgTypePush:
		return c.handlePush(payload)
	case MsgTypeHeartbeat, MsgTypeStream:
		// The engine echoes a heartbeat only after receiving one, and streams
		// only to a request that asked for a stream. This SDK sends neither,
		// so there is nothing to route.
		c.logger.Debug("ignoring frame", "msg_type", fmt.Sprintf("0x%02x", msgType))
	default:
		c.logger.Warn("ignoring frame of unknown type", "msg_type", fmt.Sprintf("0x%02x", msgType))
	}
	return nil
}

// handleResponse completes the pending request a RESPONSE or ERROR frame
// answers. Must be called with c.mu held.
//
// An ERROR frame that matches no pending request is logged, because nothing
// else will report it. That covers a request that already timed out, a body
// with no usable correlation id, and the engine's connection-limit rejection,
// which carries the sentinel id "__acton_connection_rejected__".
func (c *baseClient) handleResponse(msgType byte, payload any) {
	resp, ok := responseFromFrame(msgType, payload)
	if !ok {
		if msgType == MsgTypeError {
			c.logger.Error("engine error matched no pending request",
				"correlation_id", frameCorrelationID(payload), "error", errorFrameText(payload))
			return
		}
		c.logger.Warn("dropping malformed response frame")
		return
	}

	if !resp.Success && resp.CorrelationID == "__acton_connection_rejected__" {
		c.rejection = resp
	}
	if c.settlePublish(resp) {
		return
	}
	pending, exists := c.pendingRequests[resp.CorrelationID]
	if !exists {
		if msgType == MsgTypeError {
			c.logger.Error("engine error matched no pending request",
				"correlation_id", resp.CorrelationID, "error", errorFrameText(payload))
		}
		return // No pending request: drain
	}

	delete(c.pendingRequests, resp.CorrelationID)
	if pending.timer != nil {
		pending.timer.Stop()
	}

	select {
	case pending.ch <- ipcResponseResult{response: resp}:
	default:
	}
}

// handlePush routes a push notification. Must be called with c.mu held. It
// returns the stream a system.shutdown detached, if any, which the caller
// closes after releasing c.mu.
func (c *baseClient) handlePush(payload any) *MessageStream {
	payloadMap, ok := payload.(map[string]any)
	if !ok {
		return nil
	}

	messageType, _ := payloadMap["message_type"].(string)

	// Handle system.shutdown internally
	if messageType == "system.shutdown" {
		return c.handleShutdown(payloadMap)
	}

	// Handle system.response.topology
	if messageType == "system.response.topology" {
		c.handleTopologyResponse(payloadMap)
		return nil
	}

	// Handle system.response.subscriptions
	if messageType == "system.response.subscriptions" {
		c.handleSubscriptionsResponse(payloadMap)
		return nil
	}

	// Skip the transport's own envelope broadcasts, which only a "*"
	// subscription ever sees. The message inside each one arrives separately
	// under its own Emergent message type.
	if !IsEmergentMessageType(messageType) {
		c.logger.Debug("skipping non-Emergent IPC broadcast", "message_type", messageType)
		return nil
	}

	// Forward to message stream
	if c.messageStream == nil {
		return nil
	}
	wirePayload, ok := wireMessageFromPush(payloadMap["payload"])
	if !ok {
		c.logger.Warn("dropping push with a malformed message", "message_type", messageType)
		return nil
	}

	msg := MessageFromWire(wirePayload)
	// Auto-unwrap exec-source stdout payloads when configured
	if c.unwrapStdout && !strings.HasPrefix(string(msg.MessageType), "system.") {
		msg.UnwrapStdout()
	}
	c.logger.Debug("received message", "message_type", msg.MessageType, "source", msg.Source)
	c.messageStream.push(msg)
	return nil
}

// wireMessageFromPush reads the Emergent message a push notification carries
// as its payload. The id, message_type and source must be strings and
// timestamp_ms a number. correlation_id and causation_id must be strings when
// present, and a nil there reads as absent. It reports false for anything
// else, so a message of the wrong shape never reaches the subscriber.
func wireMessageFromPush(payload any) (map[string]any, bool) {
	wire, ok := payload.(map[string]any)
	if !ok {
		return nil, false
	}
	for _, field := range []string{"id", "message_type", "source"} {
		if _, isString := wire[field].(string); !isString {
			return nil, false
		}
	}
	if _, isNumber := wireUint64(wire["timestamp_ms"]); !isNumber {
		return nil, false
	}
	for _, field := range []string{"correlation_id", "causation_id"} {
		if value := wire[field]; value != nil {
			if _, isString := value.(string); !isString {
				return nil, false
			}
		}
	}
	return wire, true
}

// handleShutdown acts on a system.shutdown broadcast. Must be called with c.mu
// held. When the broadcast targets this primitive's kind it detaches the
// message stream and returns it. It must not close the stream itself: see
// closeStream.
func (c *baseClient) handleShutdown(payloadMap map[string]any) *MessageStream {
	// payloadMap is the push notification. Its payload is the EmergentMessage
	// envelope, and the kind sits in that envelope's own payload.
	shutdownKind, found := ExtractShutdownKind(payloadMap["payload"])
	if !found {
		c.logger.Info("received shutdown signal", "kind", "unknown")
		return nil
	}
	c.logger.Info("received shutdown signal", "kind", shutdownKind)

	if !strings.EqualFold(shutdownKind, string(c.primitiveKind)) {
		return nil
	}
	c.logger.Info("shutting down (engine requested)")
	c.shutdownRequested = true
	if c.stopSession != nil {
		c.stopSession()
	}
	if len(c.streams) > 0 {
		go c.interruptStreams()
	}
	return c.detachStream()
}

// handleTopologyResponse completes a pending GetTopology call.
// Must be called with c.mu held: it reads and deletes from
// c.pendingTopologyRequests, which callers and request timers also mutate.
func (c *baseClient) handleTopologyResponse(payloadMap map[string]any) {
	wirePayload, ok := payloadMap["payload"].(map[string]any)
	if !ok {
		return
	}

	correlationID, _ := wirePayload["correlation_id"].(string)
	if correlationID == "" {
		return
	}

	pending, exists := c.pendingTopologyRequests[correlationID]
	if !exists {
		return
	}
	delete(c.pendingTopologyRequests, correlationID)
	if pending.timer != nil {
		pending.timer.Stop()
	}

	// Extract primitives from the nested payload
	innerPayload, _ := wirePayload["payload"].(map[string]any)
	primitivesRaw, _ := innerPayload["primitives"].([]any)
	state := topologyStateFromWire(primitivesRaw)

	select {
	case pending.ch <- state:
	default:
	}
}

// topologyStateFromWire builds a TopologyState from the decoded "primitives"
// list of a system.response.topology payload. Entries that are not maps are
// skipped. It is pure, so both wire formats are tested without a socket.
func topologyStateFromWire(primitivesRaw []any) *TopologyState {
	state := &TopologyState{}
	for _, pRaw := range primitivesRaw {
		if pm, ok := pRaw.(map[string]any); ok {
			state.Primitives = append(state.Primitives, topologyPrimitiveFromWire(pm))
		}
	}
	return state
}

// topologyPrimitiveFromWire builds one TopologyPrimitive from its decoded map.
func topologyPrimitiveFromWire(pm map[string]any) TopologyPrimitive {
	tp := TopologyPrimitive{}
	tp.Name, _ = pm["name"].(string)
	tp.Kind, _ = pm["kind"].(string)
	tp.State, _ = pm["state"].(string)
	tp.Publishes = wireStrings(pm["publishes"])
	tp.Subscribes = wireStrings(pm["subscribes"])

	// The PID is a float64 over JSON and an integer kind over MessagePack.
	if pid, ok := wireUint32(pm["pid"]); ok {
		tp.PID = &pid
	}
	if errStr, ok := pm["error"].(string); ok {
		tp.Error = &errStr
	}
	return tp
}

// wireStrings returns the strings of a decoded wire list, skipping any other
// element. It returns nil for a value that is not a list.
func wireStrings(value any) []string {
	items, _ := value.([]any)
	var result []string
	for _, item := range items {
		if s, ok := item.(string); ok {
			result = append(result, s)
		}
	}
	return result
}

// handleSubscriptionsResponse completes a pending GetMySubscriptions call.
// Must be called with c.mu held: it reads and deletes from
// c.pendingSubscriptionRequests, which callers and request timers also mutate.
func (c *baseClient) handleSubscriptionsResponse(payloadMap map[string]any) {
	wirePayload, ok := payloadMap["payload"].(map[string]any)
	if !ok {
		return
	}

	correlationID, _ := wirePayload["correlation_id"].(string)
	if correlationID == "" {
		return
	}

	pending, exists := c.pendingSubscriptionRequests[correlationID]
	if !exists {
		return
	}
	delete(c.pendingSubscriptionRequests, correlationID)
	if pending.timer != nil {
		pending.timer.Stop()
	}

	// Extract subscribes list from nested payload
	innerPayload, _ := wirePayload["payload"].(map[string]any)
	result := wireStrings(innerPayload["subscribes"])

	select {
	case pending.ch <- result:
	default:
	}
}

func (c *baseClient) sendRequest(ctx context.Context, msgType byte, payload any, correlationID string) (*IpcResponse, error) {
	requestCtx, cancel, timer := c.requestDeadline(ctx, "request timed out")
	defer cancel()
	resultCh := make(chan ipcResponseResult, 1)
	frame, err := EncodeFrame(msgType, payload, c.format)
	if err != nil {
		return nil, fmt.Errorf("encode error: %w", err)
	}

	// Take the connection and register under one lock so close sees this request.
	c.mu.Lock()
	conn, err := c.activeConn()
	if err == nil {
		c.pendingRequests[correlationID] = &pendingRequest{ch: resultCh, timer: timer}
	}
	c.mu.Unlock()
	if err != nil {
		return nil, err
	}
	defer func() {
		c.mu.Lock()
		delete(c.pendingRequests, correlationID)
		c.mu.Unlock()
	}()
	if err := c.writeFrame(requestCtx, conn, frame); err != nil {
		if requestCtx.Err() != nil {
			return nil, context.Cause(requestCtx)
		}
		return nil, &ConnectionError{Msg: fmt.Sprintf("failed to send: %v", err), Err: err}
	}
	select {
	case <-requestCtx.Done():
		return nil, context.Cause(requestCtx)
	case result := <-resultCh:
		return result.response, result.err
	}
}

// resolveName resolves the primitive name from the argument or EMERGENT_NAME env var.
func resolveName(name, defaultName string) string {
	if name != "" {
		return name
	}
	if envName := os.Getenv(emergentNameEnv); envName != "" {
		return envName
	}
	return defaultName
}
