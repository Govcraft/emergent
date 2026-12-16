# Evidence from one local exporter. Drop everything except a failed Read and
# its distinct call ID. The threshold handler strips that ID from the alert.
select(.resource_attributes["service.name"] == "claude-code")
| select(.name == "tool_result")
| .attributes
| select(.tool_name == "Read" and (.success == false or .success == "false"))
| select(.tool_use_id | type == "string" and length > 0)
| {tool: "Read", call: .tool_use_id}
