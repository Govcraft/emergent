import { EmergentSink, StreamSubscriber } from "../../../sdks/ts/mod.ts";

await using sink = await EmergentSink.connect("progress");
const messages = await sink.subscribe("tests.output");
const incomplete = new Set<string>();
for await (const event of new StreamSubscriber(messages, 120_000)) {
  const id = event.streamId;
  switch (event.kind) {
    case "start":
      console.log(id, "Running the SDK streaming tests");
      break;
    case "chunk":
      console.log(id, event.message.payloadAs<{ line: string }>().line);
      break;
    case "gap":
      incomplete.add(id);
      console.error(
        id,
        "Missing frames",
        event.expected,
        "through",
        event.received - 1,
      );
      break;
    case "timeout":
      incomplete.delete(id);
      console.error(id, "No output for two minutes. Result unknown.");
      break;
    case "end":
      console.log(
        id,
        event.error ?? "Tests passed",
        incomplete.delete(id) ? "(incomplete log)" : "",
      );
      break;
  }
}
