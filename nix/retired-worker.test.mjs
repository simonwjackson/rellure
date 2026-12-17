import assert from "node:assert/strict"
import { readFileSync, readdirSync } from "node:fs"
import { runInNewContext } from "node:vm"

const root = process.argv[2]
assert.deepEqual(readdirSync(root).sort(), ["index.html", "service-worker.js"])
assert.doesNotMatch(readFileSync(root + "/index.html", "utf8"), /<script/i)
const events = new Map()
const calls = []
const self = {
  addEventListener: (name, callback) => events.set(name, callback),
  skipWaiting: async () => calls.push("skipWaiting"),
  registration: { unregister: async () => calls.push("unregister") },
}
runInNewContext(readFileSync(root + "/service-worker.js", "utf8"), { self })
assert.deepEqual([...events.keys()], ["install", "activate"])
for (const callback of events.values()) {
  let work
  callback({ waitUntil: promise => { work = promise } })
  assert.equal(typeof work?.then, "function")
  await work
}
assert.deepEqual(calls, ["skipWaiting", "unregister"])
