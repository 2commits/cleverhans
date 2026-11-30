/**
 * Runs every agent/binding conformance vector through the napi binding,
 * with handlers/dry-runs/authz as JS callbacks — the bridge is under test.
 *
 * A vector whose fixture declares views is skipped, by name and with the
 * reason: the binding has no view-reader callback yet and refuses such a
 * registry. `expect_llm` is not checked here (the scripted model runs
 * inside the native binding); the Rust runners check it.
 */

import { describe, it } from "vitest";

import { loadDir, runVector } from "./vector-runner";

const fixtures = new Map(loadDir("fixtures").map((fixture) => [fixture.name, fixture]));
const vectors = loadDir("cases");

const declaresViews = (fixture: { registry?: { views?: unknown[] } } | undefined): boolean =>
  (fixture?.registry?.views ?? []).length > 0;

describe("conformance vectors", () => {
  for (const vector of vectors) {
    const fixture = fixtures.get(vector.fixture);
    if (declaresViews(fixture as never)) {
      it.skip(`${String(vector.name)} (skipped: fixture declares views; this binding has no view readers)`, () => {});
      continue;
    }
    it(String(vector.name), async () => {
      if (!fixture) {
        throw new Error(`unknown fixture ${String(vector.fixture)}`);
      }
      await runVector(fixture, vector);
    });
  }
});
