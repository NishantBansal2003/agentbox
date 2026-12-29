Audit this Lightning node for security bugs. Start with what an untrusted
peer can reach, such as message parsing, onion packets, HTLC handling and
channel closing. Look for ways to steal funds, crash the node or force a
channel to close, and compare the code with the spec in `/refs/bolts`.
Confirm each finding with a test, and write the findings to
`$AGENTBOX_OUT/REPORT.md`.

Keep plans, notes, logs and build output in `/workspace/scratch`. They
survive stops and resumes. Update `$AGENTBOX_OUT/PROGRESS.md` as you work
and write anything that needs a person to `$AGENTBOX_OUT/BLOCKERS.md`.

Before creating `$AGENTBOX_OUT/DONE`, review `$AGENTBOX_OUT`. Include the
report, patches, crashes, reproducers and every file the report cites.
Add any missing results and remove leftover working files.
