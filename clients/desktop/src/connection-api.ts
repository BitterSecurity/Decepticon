import { invoke } from "@tauri-apps/api/core";
import { nativeDesktop } from "./quantum";

export type ConnectionProfile = {
  model_base_url: string;
  forced_model: string;
  openshell_endpoint: string;
  openshell_image: string;
  browser_provider: "none" | "obscura";
};
export type ConnectionStatus = {
  profile: ConnectionProfile | null;
  key_present: boolean;
  ready: boolean;
  source: "saved" | "environment";
  restart_required: boolean;
};

export async function readConnection(): Promise<ConnectionStatus> {
  if (!nativeDesktop()) throw new Error("Connection settings require the native desktop app.");
  return invoke<ConnectionStatus>("connection_status");
}

export async function saveConnection(profile: ConnectionProfile, apiKey: string | null): Promise<ConnectionStatus> {
  if (!nativeDesktop()) throw new Error("Connection settings require the native desktop app.");
  return invoke<ConnectionStatus>("connection_save", { input: { profile, api_key: apiKey } });
}
