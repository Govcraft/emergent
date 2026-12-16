package emergent

import (
	"bytes"
	"context"
	"net"
	"reflect"
	"strings"
	"testing"
	"time"
)

func TestAuthenticateAgent(t *testing.T) {
	client, _ := unitClient(t)
	socket, peer := net.Pipe()
	defer socket.Close()
	defer peer.Close()
	if err := peer.SetReadDeadline(time.Now().Add(2 * time.Second)); err != nil {
		t.Fatal(err)
	}
	client.conn = socket
	handler := &EmergentHandler{baseClient: client}
	nonce := strings.Repeat("ab", 32)
	metadata := map[string]any{"verified_agent": map[string]any{
		"uri":    "agent://agents.example/assistant/chat/llm_chat_01h455vb4pex5vsknk084sn02q",
		"issuer": "agents.example", "capabilities": []any{"assistant/chat"}, "token_id": "attestation",
		"expires_at": "2027-01-01T00:00:00Z",
	}}
	type result struct {
		agent *VerifiedAgent
		err   error
	}
	done := make(chan result, 1)
	go func() {
		identity, err := handler.AuthenticateAgent(context.Background(), "fabric", "token", func(data []byte) ([]byte, error) {
			if string(data) != "emergent-agent-v1\nunit_handler\nfabric\n"+nonce+"\ntoken" {
				return nil, &ProtocolError{Msg: "unexpected transcript"}
			}
			return bytes.Repeat([]byte{10}, 64), nil
		})
		done <- result{identity, err}
	}()
	for _, step := range []struct {
		kind          string
		fields, reply map[string]any
	}{
		{"AgentChallenge", map[string]any{"name": "unit_handler", "audience": "fabric"}, map[string]any{"name": "unit_handler", "audience": "fabric", "challenge": nonce}},
		{"AgentAuthenticate", map[string]any{"token": "token", "signature": strings.Repeat("0a", 64)}, metadata},
	} {
		frameBytes := make([]byte, 4096)
		n, err := peer.Read(frameBytes)
		if err != nil {
			t.Fatal(err)
		}
		frame, err := TryDecodeFrame(frameBytes[:n])
		if err != nil || frame == nil || frame.MsgType != MsgTypeRequest {
			t.Fatalf("expected private request frame, got %v, %v", frame, err)
		}
		request := frame.Payload.(map[string]any)
		if request["target"] != "message_broker" || request["message_type"] != step.kind || request["expects_reply"] != true || !reflect.DeepEqual(request["payload"], step.fields) {
			t.Fatalf("unexpected request: %v", request)
		}
		feedFrames(client, mustEncode(t, MsgTypeResponse, map[string]any{
			"correlation_id": request["correlation_id"], "success": true, "payload": step.reply,
		}))
	}
	res := <-done
	msg := &EmergentMessage{Metadata: metadata}
	identity, ok := msg.VerifiedAgent()
	if res.err != nil || !ok || !reflect.DeepEqual(identity, res.agent) || identity.TokenID != "attestation" {
		t.Fatalf("invalid agent: %+v, %v", res.agent, res.err)
	}
}

func TestRejectUnexpectedAgentChallenge(t *testing.T) {
	for key, value := range map[string]string{"name": "another", "audience": "elsewhere", "challenge": strings.Repeat("z", 64)} {
		reply := map[string]any{"name": "assistant", "audience": "fabric", "challenge": strings.Repeat("ab", 32)}
		reply[key] = value
		if _, err := agentTranscript("assistant", "fabric", "token", reply); err == nil || strings.Contains(err.Error(), "token") {
			t.Errorf("unexpected result for %s: %v", key, err)
		}
	}
}

func TestRejectMalformedAgentMetadata(t *testing.T) {
	for key, value := range map[string]any{"issuer": "another", "uri": "", "capabilities": []any{"a", nil}} {
		agent := map[string]any{"uri": "agent://agents.example/a/subject", "issuer": "agents.example", "token_id": "token", "expires_at": "2027-01-01T00:00:00Z", "capabilities": []any{"a"}}
		agent[key] = value
		if _, ok := verifiedAgentFromMetadata(map[string]any{"verified_agent": agent}); ok {
			t.Errorf("accepted malformed %s", key)
		}
	}
}
