package emergent

import (
	"context"
	"errors"
	"io"
	"net"
	"testing"
	"time"
)

func TestStalledFrameDeadline(t *testing.T) {
	client, _ := unitClient(t)
	client.timeout = 100 * time.Millisecond
	conn, peer := net.Pipe()
	defer conn.Close()
	defer peer.Close()
	client.conn = conn
	result := make(chan error, 1)
	msg := causeMessage(t)
	go func() { result <- client.publishInternalAck(context.Background(), msg) }()
	// Accept only a prefix. Reusing the connection would corrupt framing.
	_ = peer.SetReadDeadline(time.Now().Add(time.Second))
	if _, err := io.ReadFull(peer, make([]byte, 2)); err != nil {
		t.Fatal(err)
	}
	select {
	case err := <-result:
		var timeout *TimeoutError
		if !errors.As(err, &timeout) {
			t.Fatalf("want timeout, got %v", err)
		}
	case <-time.After(time.Second):
		t.Fatal("write outlived request timeout")
	}
	assertNoPendingRequests(t, client)
	if _, err := peer.Read(make([]byte, 1)); !errors.Is(err, io.EOF) {
		t.Fatalf("expected EOF after partial write, got %v", err)
	}
}

func TestQueuedWriteHonorsCancellation(t *testing.T) {
	client, _ := unitClient(t)
	conn, peer := net.Pipe()
	defer conn.Close()
	defer peer.Close()
	client.conn = conn
	msg := causeMessage(t)
	first := make(chan error, 1)
	go func() { first <- client.publishInternal(msg) }()
	_ = peer.SetReadDeadline(time.Now().Add(time.Second))
	if _, err := io.ReadFull(peer, make([]byte, 1)); err != nil {
		t.Fatal(err)
	}
	ctx, cancel := context.WithTimeout(context.Background(), 40*time.Millisecond)
	defer cancel()
	second := make(chan error, 1)
	go func() { second <- client.publishInternalAck(ctx, msg) }()
	select {
	case err := <-second:
		if !errors.Is(err, context.DeadlineExceeded) {
			t.Fatalf("want context deadline, got %v", err)
		}
	case <-time.After(time.Second):
		t.Fatal("waiting for writer ignored context")
	}
	assertNoPendingRequests(t, client)
	if _, err := peer.Read(make([]byte, 4096)); err != nil {
		t.Fatal(err)
	}
	if err := <-first; err != nil {
		t.Fatal(err)
	}
}

func TestTimeoutBeforeFirstByteLeavesWriterUsable(t *testing.T) {
	client, _ := unitClient(t)
	conn, peer := net.Pipe()
	defer conn.Close()
	defer peer.Close()
	client.conn = conn
	ctx, cancel := context.WithTimeout(context.Background(), 50*time.Millisecond)
	defer cancel()
	if err := client.writeFrame(ctx, conn, []byte("expired")); !errors.Is(err, context.DeadlineExceeded) {
		t.Fatalf("want deadline, got %v", err)
	}
	sent := make(chan error, 1)
	go func() { sent <- client.writeFrame(context.Background(), conn, []byte("next")) }()
	_ = peer.SetReadDeadline(time.Now().Add(time.Second))
	buf := make([]byte, 4)
	if _, err := io.ReadFull(peer, buf); err != nil {
		t.Fatal(err)
	}
	if string(buf) != "next" {
		t.Fatalf("unexpected wire data: %q", buf)
	}
	if err := <-sent; err != nil {
		t.Fatal(err)
	}
}
