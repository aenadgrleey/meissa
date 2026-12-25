// Translate the draft in the window the request came from.
for (let attempt = 0; attempt < 3; attempt++) {
  const { draft } = await remote.state();
  const translation = await machine.translator.run({ text: draft.text });
  switch (translation.state) {
    case "unsupported":
      return translation.reason;
    case "done":
      try {
        await remote.setDraft({ text: translation.text, rev: draft.rev });
        return translation.text;
      } catch (error) {
        // The user typed meanwhile. Read the new draft and translate that.
        if (error instanceof Error && error.code === "stale") continue;
        throw error;
      }
  }
}
return "The draft kept changing";
