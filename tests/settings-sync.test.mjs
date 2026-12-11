import assert from "node:assert/strict";
import test from "node:test";
import {
  mergeAppliedTagging,
  mergeSavedSettings,
  reconcileRefreshedSettings,
  settingsSaveSignature,
  taggingSignature,
} from "../src/settings-sync.ts";

function sampleSettings(profiles = [
  {
    id: "p1",
    name: "Profile 1",
    inputDir: "/in/1",
    outputDir: "/out/1",
    enabled: true,
    deletePolicy: "trash",
    tagging: { enabled: false, selectionMode: "single", labels: [] },
  },
]) {
  return {
    profiles,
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

test("initial load adopts remote profiles without marking settings dirty", () => {
  const empty = sampleSettings([]);
  const remote = sampleSettings();

  const reconciled = reconcileRefreshedSettings(empty, empty, remote, {
    initialLoad: true,
    forceReload: false,
  });
  assert.deepEqual(reconciled.settings.profiles.map((p) => p.id), ["p1"]);
  assert.deepEqual(reconciled.persistedSettings.profiles.map((p) => p.id), ["p1"]);
  assert.equal(
    settingsSaveSignature(reconciled.settings),
    settingsSaveSignature(reconciled.persistedSettings),
  );
});

test("manual refresh adopts remotely added profiles when local settings have no edits", () => {
  const baseline = sampleSettings();
  const remote = sampleSettings([
    ...baseline.profiles,
    {
      id: "external",
      name: "External",
      inputDir: "/in/2",
      outputDir: "/out/2",
      enabled: true,
      deletePolicy: "trash",
      tagging: { enabled: false, selectionMode: "single", labels: [] },
    },
  ]);

  const reconciled = reconcileRefreshedSettings(baseline, baseline, remote, {
    initialLoad: false,
    forceReload: false,
  });
  assert.deepEqual(reconciled.settings.profiles.map((p) => p.id), ["p1", "external"]);
  assert.deepEqual(reconciled.persistedSettings.profiles.map((p) => p.id), ["p1", "external"]);
  assert.equal(
    settingsSaveSignature(reconciled.settings),
    settingsSaveSignature(reconciled.persistedSettings),
  );
});

test("manual refresh preserves local edits without advancing expectedProfileIds baseline", () => {
  const baseline = sampleSettings();
  const localDirty = {
    ...baseline,
    profiles: [{ ...baseline.profiles[0], name: "Edited Locally" }],
  };
  const remote = {
    ...sampleSettings([
      ...baseline.profiles,
      {
        id: "external",
        name: "External",
        inputDir: "/in/2",
        outputDir: "/out/2",
        enabled: true,
        deletePolicy: "trash",
        tagging: { enabled: false, selectionMode: "single", labels: [] },
      },
    ]),
    paused: false,
  };

  const reconciled = reconcileRefreshedSettings(localDirty, baseline, remote, {
    initialLoad: false,
    forceReload: false,
  });
  assert.equal(reconciled.settings.profiles[0].name, "Edited Locally");
  assert.equal(reconciled.settings.paused, false);
  assert.deepEqual(reconciled.persistedSettings.profiles.map((p) => p.id), ["p1"]);
});

test("mergeSavedSettings preserves concurrent pause and credential updates", () => {
  const submitted = sampleSettings();
  const submittedSignature = settingsSaveSignature(submitted);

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

test("mergeAppliedTagging preserves unsaved profiles, extensions, and newer tagging edits", () => {
  const base = sampleSettings();
  const submittedTagging = {
    enabled: true,
    selectionMode: "multiple",
    labels: [{ id: "l1", name: "Contract", description: "Legal contracts" }],
  };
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
    profiles: [{ ...base.profiles[0], tagging: submittedTagging }, unsavedProfile],
  };
  const saved = {
    ...base,
    profiles: [{ ...base.profiles[0], tagging: submittedTagging }],
  };

  const merged = mergeAppliedTagging(current, saved, "p1", taggingSignature(submittedTagging));
  assert.equal(merged.profiles.length, 2);
  assert.equal(merged.profiles[0].tagging.labels[0].name, "Contract");
  assert.equal(merged.profiles[1].id, "p2-draft");
  assert.deepEqual(merged.enabledExtensions, ["pdf", "docx", "md"]);

  // If user continued editing tagging while IPC was in flight, keep the newer local tagging.
  const editedDuringFlight = {
    ...current,
    profiles: [
      {
        ...base.profiles[0],
        tagging: {
          ...submittedTagging,
          labels: [...submittedTagging.labels, { id: "l2", name: "Invoice", description: "" }],
        },
      },
      unsavedProfile,
    ],
  };
  const preserved = mergeAppliedTagging(
    editedDuringFlight,
    saved,
    "p1",
    taggingSignature(submittedTagging),
  );
  assert.equal(preserved.profiles[0].tagging.labels.length, 2);
});
