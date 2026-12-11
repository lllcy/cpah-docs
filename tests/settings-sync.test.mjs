import assert from "node:assert/strict";
import test from "node:test";
import { mergeAppliedTagging, mergeSavedSettings, settingsSaveSignature } from "../src/settings-sync.ts";

function sampleSettings() {
  return {
    profiles: [
      {
        id: "p1",
        name: "Profile 1",
        inputDir: "/in/1",
        outputDir: "/out/1",
        enabled: true,
        deletePolicy: "trash",
        tagging: { enabled: false, selectionMode: "single", labels: [] },
      },
    ],
    monitoringPaused: false,
    paused: true,
    classificationPaused: true,
    mineruBaseUrl: "https://mineru.net/api/v4",
    mineruConfigured: false,
    enabledExtensions: ["pdf", "docx"],
    agent: {
      modelType: "llm",
      baseUrl: "https://api.example.com/v1",
      model: "gpt-4o-mini",
      configured: false,
      concurrency: 2,
    },
  };
}

test("mergeSavedSettings preserves concurrent pause and credential updates", () => {
  const submitted = sampleSettings();
  const submittedSignature = settingsSaveSignature(submitted);

  // User toggled paused and configured credentials while save_settings was in flight.
  const current = {
    ...submitted,
    paused: false,
    monitoringPaused: true,
    mineruConfigured: true,
    agent: { ...submitted.agent, configured: true },
  };
  const saved = {
    ...submitted,
    profiles: [{ ...submitted.profiles[0], inputDir: "/canonical/in/1" }],
  };

  const merged = mergeSavedSettings(current, saved, submittedSignature);
  assert.equal(merged.profiles[0].inputDir, "/canonical/in/1");
  assert.equal(merged.paused, false);
  assert.equal(merged.monitoringPaused, true);
  assert.equal(merged.mineruConfigured, true);
  assert.equal(merged.agent.configured, true);
});

test("mergeAppliedTagging preserves unsaved profiles and extension toggles", () => {
  const base = sampleSettings();
  const unsavedProfile = {
    id: "p2-draft",
    name: "Draft",
    inputDir: "",
    outputDir: "",
    enabled: true,
    deletePolicy: "trash",
    tagging: { enabled: false, selectionMode: "single", labels: [] },
  };
  const current = {
    ...base,
    enabledExtensions: ["pdf", "docx", "md"],
    profiles: [...base.profiles, unsavedProfile],
  };
  const saved = {
    ...base,
    profiles: [
      {
        ...base.profiles[0],
        tagging: {
          enabled: true,
          selectionMode: "multiple",
          labels: [{ id: "l1", name: "Contract", description: "Legal contracts" }],
        },
      },
    ],
  };

  const merged = mergeAppliedTagging(current, saved, "p1");
  assert.equal(merged.profiles.length, 2);
  assert.equal(merged.profiles[0].tagging.enabled, true);
  assert.equal(merged.profiles[0].tagging.labels[0].name, "Contract");
  assert.equal(merged.profiles[1].id, "p2-draft");
  assert.deepEqual(merged.enabledExtensions, ["pdf", "docx", "md"]);
});
