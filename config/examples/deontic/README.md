# Can an editor be required to publish a report and forbidden to publish it?

Yes. Run this workflow twice with the same assignment and embargo. In one run, the deadline passes without publication. In the other, a receipt shows that someone published the report. The first run misses a duty. The second fulfills that duty and breaches the embargo.

Everything is simulated. No document leaves your machine.

## Run the checks

Use Emergent and marketplace 0.18.0 or later, jq and Python 3. The example
uses the Linux installation directory `~/.local/share/emergent/primitives/bin`.
Set `PRIMITIVE_BIN` to the directory containing your marketplace binaries
if you installed them elsewhere. For a source build, run
`cargo build --locked --workspace --bins` in
[emergent-primitives](https://github.com/Govcraft/emergent-primitives) and
point `PRIMITIVE_BIN` at that checkout’s absolute `target/debug` path.

From the Emergent repository root, run

```sh
python3 config/examples/deontic/verify.py
```

Each case starts an engine with its own socket, files and databases. The verifier checks event types, verdicts, correlation and causation in the event store. Use `EMERGENT_BIN` to select another engine binary.

| Case | What changes | Outcome |
| --- | --- | --- |
| embargo | Default assignment, no receipt | Conflict, missed deadline, duty to report |
| clear | Remove the embargo | Simulated publication fulfills the duty |
| breach | Supply a receipt during the embargo | Same observation fulfills the duty and breaches the prohibition |
| denied | Use a guest principal | Cedar denies by default, neither norm matches and the duty remains |
| unavailable | Remove the embargo and the publishing tool | No publication despite authorization and permission |
| unknown | Omit the embargo fact | Two errors, a partial join and no dispatch |
| restart | Stop before the deadline and restart after it without a source | One missed duty marked `on_restart` |
| refused | Omit `exec.exit` from the source’s declared outputs | Cedar grants access but the engine refuses the undeclared exit status |

## Compare the counts with the evidence

The `count-run` subscriber watches proposals, Cedar decisions, engine
errors and receipts. It publishes `tally.closed` after 750 ms of quiet
on those topics for one correlation ID. The verifier compares the counts,
breakdown and time range with the rows in SQLite. The restart case closes the
tally before stopping the engine. It checks that the stored summary survives
and the restarted workflow produces no second summary.

In the `refused` case, `exec-source` succeeds but its exit status is
undeclared. The engine reports that refusal on `system.error.assignment`.
The receipt count is still zero. The embargo explains the missing receipt.
The refusal is a separate configuration mistake. See
[Count activity by run](../../../docs/primitives/tally.md) for how to
interpret these findings.

## Follow a single case

For the default configuration with installed binaries, copy the fixtures to a fresh directory. Use a new directory for each run because the duty key and closed state survive a restart.

```sh
demo=$(mktemp -d)
cp config/examples/deontic/* "$demo/"
(
  cd "$demo" || exit 1
  emergent --config emergent.toml
)
```

After three seconds you should see `obligation.violated` and `report.opened`. Press Ctrl+C to stop. The second duty has its own 30-second deadline. This example has no producer for waivers or report submissions.

1. [case.json](case.json) assigns the editor a duty. The proposal follows `obligation.opened` so the duty already exists when the checks run.
2. Five subscribers examine the same proposal. The [tool inventory](tools.json) lists the capability. [Cedar](access.cedar) grants access. The [norms](norms.json) both permit the editor to publish and prohibit publication under embargo. The obligation handler reports an active duty.
3. [join-handler](emergent.toml) waits for the named set of five answers. Independent subscribers check for conflict and eligibility. Only the latter simulates a publication. Missing results produce `decision.partial` after 1.5 seconds.
4. On a conflict, the workflow checks [evidence.json](evidence.json) for an external receipt. Only an observed act can breach the embargo. The deadline can expire even if no act ever occurs.

To reproduce the breach, put a copy of the case object with an additional `evidence` field into the evidence array before starting the engine. From the copied directory, run

```sh
jq '[. + {evidence:"external-receipt"}]' case.json > evidence.json
```

## Before connecting a real tool

This example assumes one proposal per case and trusted fixtures. Derive identity, context and evidence from authoritative sources. Check the current facts again before an irreversible action. The tool inventory only describes registered actions. Live availability requires a real capability check.

The duty clock uses receipt time at the handler. Each instance needs a private database. Preserve the original rule files when replaying historical evidence. A timeout, an authorization denial and a prohibition are separate findings.
