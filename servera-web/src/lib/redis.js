import Redis from "ioredis";

let redis;

function getRedis() {
  if (!redis) {
    // Connection details come from the environment only.
    const { REDIS_HOST, REDIS_PORT, REDIS_PASSWORD } = process.env;
    if (!REDIS_HOST) {
      throw new Error("REDIS_HOST is not set (see .env.example)");
    }
    redis = new Redis({
      host: REDIS_HOST,
      port: parseInt(REDIS_PORT || "6379", 10),
      password: REDIS_PASSWORD || undefined,
      maxRetriesPerRequest: 3,
      connectTimeout: 5000,
      lazyConnect: true,
    });
    redis.on("error", (err) => console.error("[Redis]", err.message));
  }
  return redis;
}

export default getRedis;
