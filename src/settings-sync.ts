import type { AppSettings, TaggingConfig, WatchProfile } from "./types";

export function profileSignature(profile: WatchProfile) {
  return JSON.stringify([
    profile.id,
    profile.name,
    profile.inputDir,
    profile.outputDir,
    profile.enabled,
    profile.deletePolicy,
    profile.tagging,
  ]);
}

export function profilesSignature(profiles: WatchProfile[]) {
  return JSON.stringify(profiles.map(profileSignature));
}

export function settingsSaveSignature(settings: AppSettings) {
  return JSON.stringify([
    profilesSignature(settings.profiles),
    settings.enabledExtensions,
  ]);
}

export function taggingSignature(tagging: TaggingConfig) {
  return JSON.stringify(tagging);
}

export function reconcileRefreshedSettings(
  current: AppSettings,
  previousPersisted: AppSettings,
  remote: AppSettings,
  options: { initialLoad: boolean; forceReload: boolean },
): { settings: AppSettings; persistedSettings: AppSettings } {
  if (options.initialLoad || options.forceReload) {
    return { settings: remote, persistedSettings: remote };
  }
  const localDirty = settingsSaveSignature(current) !== settingsSaveSignature(previousPersisted);
  if (!localDirty) {
    return { settings: remote, persistedSettings: remote };
  }
  // Keep previousPersisted profiles/extensions as the optimistic-concurrency baseline
  // while local edits exist, so autosave cannot silently overwrite concurrent remote changes.
  const runtimeFlags = {
    monitoringPaused: remote.monitoringPaused,
    paused: remote.paused,
    classificationPaused: remote.classificationPaused,
    mineruConfigured: remote.mineruConfigured,
    agent: remote.agent,
    update: remote.update,
  };
  return {
    settings: { ...current, ...runtimeFlags },
    persistedSettings: { ...previousPersisted, ...runtimeFlags },
  };
}

export function mergeSavedSettings(
  current: AppSettings,
  saved: AppSettings,
  submittedSignature: string,
): AppSettings {
  if (settingsSaveSignature(current) !== submittedSignature) {
    return current;
  }
  return {
    ...current,
    profiles: saved.profiles,
    enabledExtensions: saved.enabledExtensions,
    mineruBaseUrl: saved.mineruBaseUrl,
  };
}

export function mergeAppliedTagging(
  current: AppSettings,
  saved: AppSettings,
  profileId: string,
  submittedTaggingSignature?: string,
): AppSettings {
  const updatedProfile = saved.profiles.find((profile) => profile.id === profileId);
  if (!updatedProfile) return current;
  return {
    ...current,
    profiles: current.profiles.map((profile) => {
      if (profile.id !== profileId) return profile;
      if (submittedTaggingSignature !== undefined && taggingSignature(profile.tagging) !== submittedTaggingSignature) {
        return profile;
      }
      return { ...profile, tagging: updatedProfile.tagging };
    }),
  };
}
