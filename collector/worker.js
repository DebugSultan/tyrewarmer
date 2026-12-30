// Receives the anonymous reports of who chose to send them, and keeps the day and what they say.
// Neither the address they come from nor anything else about the sender is written down.

import { check } from "./check.js";

const MOST = 8192;
const answer = (status) => new Response(null, { status });

export default {
  async fetch(request, env) {
    if (new URL(request.url).pathname !== "/report") return answer(404);
    if (request.method !== "POST") return answer(405);
    // Only to stop who sends too many: it is forgotten within a minute.
    const { success } = await env.LIMIT.limit({ key: request.headers.get("cf-connecting-ip") ?? "" });
    if (!success) return answer(429);
    if (Number(request.headers.get("content-length") ?? Infinity) > MOST) return answer(413);
    const text = await request.text();
    if (text.length > MOST) return answer(413);
    let report, kind;
    try {
      kind = check((report = JSON.parse(text)));
    } catch {}
    if (!kind) return answer(400);
    await env.DB.prepare("INSERT INTO reports (day, kind, content) VALUES (date('now'), ?, ?)").bind(kind, JSON.stringify(report)).run();
    return answer(204);
  },
};
