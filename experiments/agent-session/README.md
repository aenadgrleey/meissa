# AgentSession transport experiment

The original prototype is archived in commit `5b06edb`. The implementation and [run instructions](../../machine/README.md) moved to Machine. Both transports streamed text through the same session contract, with tools disabled.

On 2026-12-21 the OpenAI adapter's live test passed. The model acknowledged a fresh UUID with READY and repeated it on the next turn. The access cache was added afterward and tested offline. The personal Claude profile reached its weekly usage limit. The live CLI check passed with the Pachca profile in an empty working directory. Two Claude processes produced four text deltas each. The second resumed the first session and recalled the UUID. In-memory replay after the first reply matched the second reply.
