// Runs every morning. There is no window, so there is no `remote`.
await mcp.mail.send({ to: "me", text: "Good morning" });
const events = await mcp.calendar["list-events"]({ day: "2026-12-23" });
const text = events.map((event) => `${event.start} ${event.title}`).join("\n");
await machine.records.append({ text });
return text;
