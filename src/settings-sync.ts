import type { AppSettings, WatchProfile } from "./types";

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
): AppSettings {
  const updatedProfile = saved.profiles.find((profile) => profile.id === profileId);
  if (!updatedProfile) return current;
  return {
    ...current,
    profiles: current.profiles.map((profile) =>
      profile.id === profileId ? { ...profile, tagging: updatedProfile.tagging } : profile,
    ),
  };
}
