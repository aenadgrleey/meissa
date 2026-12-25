// Ask before replacing the draft. The answer can come after a restart.
const { draft } = await remote.state();
const answer = await machine.approvals.request({ summary: `Replace "${draft.text}"?` });
switch (answer.state) {
  case "denied":
    return answer.reason;
  case "approved":
    await remote.setDraft({ text: "Approved text", rev: draft.rev });
    return "replaced";
}
