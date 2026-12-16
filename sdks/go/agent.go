package emergent

import (
	"context"
	"crypto/ed25519"
	"encoding/hex"
	"strings"
	"unicode"
)

// VerifiedAgent records what the engine verified for a publishing connection.
// Topic permissions still come from the topology.
type VerifiedAgent struct {
	URI          string   `json:"uri" msgpack:"uri"`
	Issuer       string   `json:"issuer" msgpack:"issuer"`
	Capabilities []string `json:"capabilities" msgpack:"capabilities"`
	TokenID      string   `json:"token_id" msgpack:"token_id"`
	ExpiresAt    string   `json:"expires_at" msgpack:"expires_at"`
}

// VerifiedAgent reads the publisher's identity from a trusted engine.
// It cannot authenticate locally constructed or imported messages.
func (m *EmergentMessage) VerifiedAgent() (*VerifiedAgent, bool) {
	return verifiedAgentFromMetadata(m.Metadata)
}

func validAgentText(value string) bool {
	return strings.TrimSpace(value) != "" && strings.IndexFunc(value, unicode.IsControl) < 0
}

func verifiedAgentFromMetadata(metadata any) (*VerifiedAgent, bool) {
	fields, _ := metadata.(map[string]any)
	agent, _ := fields["verified_agent"].(map[string]any)
	uri, _ := agent["uri"].(string)
	issuer, _ := agent["issuer"].(string)
	id, _ := agent["token_id"].(string)
	expiry, _ := agent["expires_at"].(string)
	caps, _ := agent["capabilities"].([]any)
	subject, ok := strings.CutPrefix(uri, "agent://"+issuer+"/")
	if !ok || strings.Contains(issuer, "/") || !validAgentText(issuer) || !validAgentText(subject) ||
		!validAgentText(id) || !validAgentText(expiry) || len(caps) == 0 {
		return nil, false
	}
	capabilities := make([]string, len(caps))
	for i, raw := range caps {
		capability, ok := raw.(string)
		if !ok || !validAgentText(capability) {
			return nil, false
		}
		capabilities[i] = capability
	}
	return &VerifiedAgent{URI: uri, Issuer: issuer, Capabilities: capabilities, TokenID: id, ExpiresAt: expiry}, true
}

func (c *baseClient) agentRequest(ctx context.Context, kind string, fields map[string]string) (map[string]any, error) {
	id := generateCorrelationID("req")
	reply, err := c.sendRequest(ctx, MsgTypeRequest, &IpcEnvelope{
		CorrelationID: id, Target: "message_broker", MessageType: kind, Payload: fields, ExpectsReply: true,
	}, id)
	if err != nil {
		return nil, err
	}
	payload, ok := reply.Payload.(map[string]any)
	_, refused := payload["error"]
	if !ok || !reply.Success || reply.Error != "" || reply.ErrorCode != "" || refused {
		// A peer could echo the token in its error text.
		return nil, &ProtocolError{Msg: "agent authentication refused"}
	}
	return payload, nil
}

func agentTranscript(name, audience, token string, reply map[string]any) ([]byte, error) {
	nonce, _ := reply["challenge"].(string)
	if reply["name"] != name || reply["audience"] != audience || len(nonce) != 64 || strings.ToLower(nonce) != nonce {
		return nil, &ProtocolError{Msg: "invalid agent challenge"}
	}
	if _, err := hex.DecodeString(nonce); err != nil {
		return nil, &ProtocolError{Msg: "invalid agent challenge"}
	}
	return []byte(strings.Join([]string{"emergent-agent-v1", name, audience, nonce, token}, "\n")), nil
}

// AuthenticateAgent proves the agent's identity before the first publish
// or subscription. The callback signs the supplied bytes with the agent's
// Ed25519 key. Reconnect after failure or expiry. Each socket needs a new proof.
func (c *baseClient) AuthenticateAgent(ctx context.Context, audience, token string, sign func([]byte) ([]byte, error)) (*VerifiedAgent, error) {
	if ValidatePrimitiveName(c.name) != nil || !validAgentText(audience) || !validAgentText(token) || sign == nil {
		return nil, &ProtocolError{Msg: "invalid agent authentication inputs"}
	}
	ctx, cancel := context.WithTimeoutCause(ctx, c.timeout, &TimeoutError{Msg: "agent authentication timed out", Dur: c.timeout})
	defer cancel()
	challenge, err := c.agentRequest(ctx, "AgentChallenge", map[string]string{"name": c.name, "audience": audience})
	if err != nil {
		return nil, err
	}
	data, err := agentTranscript(c.name, audience, token, challenge)
	if err != nil {
		return nil, err
	}
	signature, err := sign(data)
	if err != nil {
		return nil, err
	}
	if len(signature) != ed25519.SignatureSize {
		return nil, &ProtocolError{Msg: "expected a 64-byte Ed25519 signature"}
	}
	if err := context.Cause(ctx); err != nil {
		return nil, err
	}
	result, err := c.agentRequest(ctx, "AgentAuthenticate", map[string]string{"token": token, "signature": hex.EncodeToString(signature)})
	if err != nil {
		return nil, err
	}
	agent, ok := verifiedAgentFromMetadata(result)
	if !ok {
		return nil, &ProtocolError{Msg: "invalid agent authentication response"}
	}
	return agent, nil
}
