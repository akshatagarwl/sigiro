import { createColBuilder, defaultDisplayForKind } from "./col";
import type {
  ColKind,
  ColumnDescriptor,
  DisplayDescriptor,
  FilterDescriptor,
  Provenance,
  SchemaJSON,
  SchemaJSONVersion,
  SheetDescriptor,
  TableSchemaDefinition,
} from "./types";

/** The current `SchemaJSON` version. Bump alongside a `migrateSchemaJSON` step. */
export const SCHEMA_JSON_VERSION: SchemaJSONVersion = 1;







export function serializeSchema(definition: TableSchemaDefinition): SchemaJSON {
  return {
    version: SCHEMA_JSON_VERSION,
    columns: Object.entries(definition).map(([key, builder]) => ({
      key,
      ...builder._descriptor,
    })),
  };
}













export function deserializeSchema(json: SchemaJSON): TableSchemaDefinition {
  const definition: TableSchemaDefinition = {};
  for (const { key, ...descriptor } of json.columns) {
    definition[key] = createColBuilder(descriptor as ColumnDescriptor, {});
  }
  return definition;
}



const COL_KINDS: readonly ColKind[] = [
  "string",
  "number",
  "boolean",
  "timestamp",
  "enum",
  "array",
  "record",
  "select",
];

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

function asKind(value: unknown, key: unknown): ColKind {
  if (COL_KINDS.includes(value as ColKind)) return value as ColKind;
  
  
  if (value !== undefined) {
    console.warn(
      `[migrateSchemaJSON] Column ${JSON.stringify(key)} has unknown kind ` +
        `${JSON.stringify(value)}. Falling back to "string".`,
    );
  }
  return "string";
}

/**
 * Normalize an array column's item descriptor.
 *
 * v1 nests a full `ColumnDescriptor`; v0 carried only `{ dataType, enumValues }`
 * under `arrayItemType` — and, for non-enum items, nothing at all, which is
 * exactly how `string[]` columns used to collapse into `string` columns.
 */
function normalizeArrayItem(raw: unknown): ColumnDescriptor {
  const { key: _key, ...item } = normalizeColumn(raw);
  return item as ColumnDescriptor;
}

function isProvenance(value: unknown): value is Provenance {
  if (!isRecord(value)) return false;
  return (
    value.source === "manual" ||
    (value.source === "preset" &&
      typeof value.preset === "string" &&
      Array.isArray(value.args)) ||
    (value.source === "inferred" && typeof value.rule === "string")
  );
}

/**
 * Normalize one column from either version into a complete `ColumnDescriptor`.
 *
 * v1 payloads go through this too rather than being trusted: `fromJSON` accepts
 * user-typed text, so "it says version 1" is not evidence that its columns are
 * well-formed. Every required field is filled or defaulted here, which is what
 * makes the unchecked `as SchemaJSON` cast on untrusted input unnecessary.
 */
function normalizeColumn(raw: unknown): ColumnDescriptor & { key: string } {
  const c = isRecord(raw) ? raw : {};
  
  const kind = asKind(c.kind ?? c.dataType, c.key);

  
  
  
  const display = isRecord(c.display)
    ? (c.display as DisplayDescriptor)
    : defaultDisplayForKind(kind);

  
  
  
  
  
  const filter: FilterDescriptor | null = isRecord(c.filter)
    ? {
        ...(c.filter as Partial<FilterDescriptor>),
        type: (c.filter.type ?? "input") as FilterDescriptor["type"],
        defaultOpen: c.filter.defaultOpen === true,
        commandDisabled: c.filter.commandDisabled === true,
      }
    : null;

  const sheet: SheetDescriptor | null = isRecord(c.sheet)
    ? (c.sheet as SheetDescriptor)
    : null;

  const common = {
    label: typeof c.label === "string" ? c.label : "",
    ...(typeof c.description === "string"
      ? { description: c.description }
      : {}),
    optional: c.optional === true,
    display,
    ...(typeof c.size === "number" ? { size: c.size } : {}),
    ...(typeof c.minSize === "number" ? { minSize: c.minSize } : {}),
    hidden: c.hidden === true,
    enableHiding: c.enableHiding !== false,
    hideHeader: c.hideHeader === true,
    
    resizable: c.resizable === true,
    sortable: c.sortable === true,
    filter,
    sheet,
    provenance: (isProvenance(c.provenance)
      ? c.provenance
      : { source: "manual" }) as Provenance,
  };

  const key = typeof c.key === "string" ? c.key : "";

  if (kind === "enum") {
    return {
      key,
      ...common,
      kind: "enum",
      enumValues: Array.isArray(c.enumValues) ? (c.enumValues as string[]) : [],
    };
  }
  if (kind === "array") {
    return {
      key,
      ...common,
      kind: "array",
      
      
      arrayItem: normalizeArrayItem(c.arrayItem ?? c.arrayItemType),
    };
  }
  return { key, ...common, kind } as ColumnDescriptor & { key: string };
}

/**
 * Bring untrusted schema JSON up to the current version.
 *
 * `SchemaJSON` is persisted (the builder cache) and pasted by hand into the
 * schema editor, so every entry point that accepts it must run through here
 * first. This is the one hand-written conversion the descriptor split
 * deliberately keeps.
 *
 * v0 (no `version` field) → v1: `dataType` → `kind`, `arrayItemType` →
 * recursive `arrayItem`, and the newly-required `resizable`, `enableHiding`,
 * `hideHeader`, and `provenance` get their defaults.
 *
 * @throws if `json` is not an object with a `columns` array.
 */
export function migrateSchemaJSON(json: unknown): SchemaJSON {
  if (!isRecord(json) || !Array.isArray(json.columns)) {
    throw new Error(
      "[migrateSchemaJSON] Expected an object with a `columns` array.",
    );
  }

  if (json.version !== undefined && json.version !== SCHEMA_JSON_VERSION) {
    throw new Error(
      `[migrateSchemaJSON] Unknown schema version ${JSON.stringify(json.version)}. ` +
        `This build understands version ${SCHEMA_JSON_VERSION}.`,
    );
  }

  return {
    version: SCHEMA_JSON_VERSION,
    columns: json.columns.map(normalizeColumn),
  };
}
