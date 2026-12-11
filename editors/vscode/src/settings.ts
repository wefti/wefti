// SPDX-License-Identifier: MIT OR Apache-2.0

import * as vscode from 'vscode';
import { type BinarySettings, expandPathSetting, explicitValue, hostEnvironment } from './binary.ts';

/**
 * The object that the language server receives. `initializationOptions` and
 * `workspace/didChangeConfiguration` (`params.settings`) use this same shape.
 * Each message replaces the full object, so an absent key means "not set".
 */
export interface ServerSettings {
  readonly buildDirectory?: string;
  readonly configurePreset?: string;
  readonly dimInactiveBranches?: boolean;
  readonly syncCompileCommandsOnSave?: boolean;
}

export function primaryFolder(): vscode.WorkspaceFolder | undefined {
  const active = vscode.window.activeTextEditor?.document.uri;
  return (active && vscode.workspace.getWorkspaceFolder(active)) ?? vscode.workspace.workspaceFolders?.[0];
}

function configuration(folder: vscode.WorkspaceFolder | undefined): vscode.WorkspaceConfiguration {
  return vscode.workspace.getConfiguration('wefti', folder?.uri);
}

function pathSetting(key: string, folder: vscode.WorkspaceFolder | undefined): string {
  const value = configuration(folder).get<string>(key, '');
  return expandPathSetting(value, folder?.uri.fsPath, hostEnvironment().homeDir);
}

export function binarySettings(folder = primaryFolder()): BinarySettings {
  return { lspPath: pathSetting('lspPath', folder), executablePath: pathSetting('executablePath', folder) };
}

export function serverSettings(folder = primaryFolder()): ServerSettings {
  const config = configuration(folder);
  const buildDirectory = pathSetting('buildDirectory', folder);
  const configurePreset = config.get<string>('configurePreset', '').trim();
  const dimInactiveBranches = explicitValue(config.inspect<boolean>('dimInactiveBranches'));
  const syncCompileCommandsOnSave = vscode.workspace.isTrusted
    ? explicitValue(config.inspect<boolean>('syncCompileCommandsOnSave'))
    : false;
  return {
    ...(buildDirectory && { buildDirectory }),
    ...(configurePreset && { configurePreset }),
    ...(typeof dimInactiveBranches === 'boolean' && { dimInactiveBranches }),
    ...(typeof syncCompileCommandsOnSave === 'boolean' && { syncCompileCommandsOnSave }),
  };
}
