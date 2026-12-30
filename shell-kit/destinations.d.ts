export const destinationVersion: 1;
export const destinationFeature: "views.destinations.v1";

export type Destination =
  | Readonly<{ version: 1; hub: string; kind: "module"; node: string; machine: string; module: string }>
  | Readonly<{ version: 1; hub: string; kind: "board"; board: string }>
  | Readonly<{ version: 1; hub: string; kind: "app"; node: string; machine: string; mount: string }>;

/** Navigation data only: unknown fields, credentials and private routes fail. */
export function destination(value: unknown): Destination;
/** Same-hub entry path. Offer only after supportsDestinations(info) succeeds. */
export function destinationPath(value: Destination): string;
/** Accepts an entry path or absolute HTTP(S) URL. Fragments must be consumed first. */
export function readDestination(value: string | URL): Destination;
/** Caller supplies independently verified identity; this does not confer access. */
export function matchesDestination(value: Destination,
  identity: { hub: string; node?: string; machine?: string }): boolean;
export function supportsDestinations(info: unknown): boolean;
