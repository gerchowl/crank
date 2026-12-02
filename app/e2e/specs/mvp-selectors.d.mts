// Types of mvp-selectors.mjs, for the design harness's check of them (e2e/design/mvp-selectors.pw.ts).
export const rail: (place: string) => string;
export const heading: string;
export const settingsSection: (label: string) => string;
export const scanButton: string;
export const pairButton: (role: "trainer" | "strap", name: string) => string;
export const pairedMark: (role: "trainer" | "strap", name: string) => string;
export const pairedRow: (roleLabel: string) => string;
export const pairedLine: (roleLabel: string) => string;
export const athleteValue: (param: string) => string;
export const athleteEdit: (label: string) => string;
export const athleteField: (name: string) => string;
export const athleteSave: string;
export const linkChip: (role: "trainer" | "strap") => string;
export const linkRetry: string;
export const linkHint: (text: string) => string;
export const workoutOption: (name: string) => string;
export const rideThis: string;
export const newWorkout: string;
export const editorName: string;
export const editorText: string;
export const editorButton: (
  word: "Save" | "Save as new" | "Ride this",
) => string;
export const editorChip: string;
export const backToLibrary: string;
export function outlineTool(word: string): string;
export const outlineRows: string;
export const outlineSelected: string;
export function outlineRow(words: string): string;
export const varRows: string;
export function varRow(words: string): string;
export const varValue: string;
export function varButton(
  word: "Apply" | "Inline" | "Delete",
  name: string,
): string;
export const editorUndo: string;
export const libraryBlocks: string;
export const libraryBlockWatts: string;
export function blockField(label: string): string;
export const blockApply: string;
export const readySheet: (state: string) => string;
export const readyDevice: (device: "trainer" | "hr", phase: string) => string;
export const readyPlan: string;
export const ride: string;
export const pill: (name: "NEO" | "HR") => string;
export const key: (word: string) => string;
export const slot: (name: string) => string;
export const neoBack: string;
export const stateLine: string;
export const banner: (id: string) => string;
export const chart: (series: "power" | "hr" | "cadence") => string;
export const confirmEnd: string;
export const summary: string;
export const outcome: string;
export const stat: (term: string) => string;
export const statWhy: (term: string) => string;
export const historyRows: string;
export const reviewButton: (workoutName: string) => string;
