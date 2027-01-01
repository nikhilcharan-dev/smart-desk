// Copies older feedback into the per-type sorted sets that the type filter reads.
// Only adds (ZADD NX), so it is safe to run again.
//
//   node --env-file=.env.local scripts/backfill-feedback-types.mjs           dry run
//   node --env-file=.env.local scripts/backfill-feedback-types.mjs --apply   write

import Redis from "ioredis";

const KEY_LIST = "servera:feedback:list";
const TYPES = ["feedback", "complaint", "discussion"];
const BATCH = 500;

const apply = process.argv.includes("--apply");
const { REDIS_HOST, REDIS_PORT, REDIS_PASSWORD } = process.env;
if (!REDIS_HOST) {
  console.error("REDIS_HOST is not set (see .env.example)");
  process.exit(1);
}

const r = new Redis({
  host: REDIS_HOST,
  port: parseInt(REDIS_PORT || "6379", 10),
  password: REDIS_PASSWORD || undefined,
  maxRetriesPerRequest: 1,
});

console.log(`${apply ? "APPLY" : "DRY RUN"} on ${REDIS_HOST}`);

const missing = Object.fromEntries(TYPES.map((t) => [t, 0]));
let read = 0;
let skipped = 0;

try {
  for (let start = 0; ; start += BATCH) {
    const rows = await r.zrange(KEY_LIST, start, start + BATCH - 1, "WITHSCORES");
    if (rows.length === 0) break;

    const found = [];
    for (let i = 0; i < rows.length; i += 2) {
      read += 1;
      let type;
      try {
        type = JSON.parse(rows[i]).type;
      } catch {}
      if (!TYPES.includes(type)) {
        skipped += 1;
        continue;
      }
      found.push({ key: `${KEY_LIST}:${type}`, type, member: rows[i], score: rows[i + 1] });
    }

    const check = r.pipeline();
    for (const f of found) check.zscore(f.key, f.member);
    const scores = await check.exec();

    const write = r.pipeline();
    found.forEach((f, i) => {
      const [err, score] = scores[i];
      if (err) throw err;
      if (score !== null) return;
      missing[f.type] += 1;
      if (apply) write.zadd(f.key, "NX", f.score, f.member);
    });
    for (const [err] of (await write.exec()) ?? []) {
      if (err) throw err;
    }
  }

  console.log(`entries read: ${read}, skipped (no known type): ${skipped}`);
  console.log(`${apply ? "added" : "would add"}:`, missing);
} finally {
  r.disconnect();
}
