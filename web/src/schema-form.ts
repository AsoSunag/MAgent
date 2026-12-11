// The New task form, built from a task type's input schema.
//
// A type's `input_schema` is JSON Schema. The form understands the parts the
// board's policies use: an object of properties that are strings (with
// pattern, length and enum), numbers, integers and booleans, and arrays of
// strings. Anything else gets a JSON box. The page checks the inputs for
// quick feedback; the board checks them again against the full schema, and
// its answer is what counts.

export type FieldKind = "text" | "textarea" | "select" | "number" | "integer" | "boolean" | "list" | "json";

export interface Field {
  name: string;
  label: string;
  kind: FieldKind;
  required: boolean;
  description?: string;
  options?: string[];
  pattern?: string;
  minLength?: number;
  maxLength?: number;
  minimum?: number;
  maximum?: number;
}

type Schema = Record<string, unknown>;

function isObject(value: unknown): value is Schema {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

function num(value: unknown): number | undefined {
  return typeof value === "number" && Number.isFinite(value) ? value : undefined;
}

/** Names that read as prose, so they get a box of several lines. */
const PROSE = /^(description|body|notes?|details|instructions|summary|text|feedback|goal)$/i;

/** A readable label from a property name: `base_ref` → `Base ref`. */
export function labelFor(name: string): string {
  const words = name.replace(/[_-]+/g, " ").replace(/([a-z])([A-Z])/g, "$1 $2").trim();
  return words.charAt(0).toUpperCase() + words.slice(1).toLowerCase();
}

/** The form's fields for an input schema, in the schema's order. */
export function fieldsFor(schema: unknown): Field[] {
  if (!isObject(schema)) return [];
  const properties = isObject(schema.properties) ? schema.properties : {};
  const required = new Set(Array.isArray(schema.required) ? schema.required.filter((r) => typeof r === "string") : []);
  return Object.entries(properties).map(([name, raw]) => fieldFor(name, isObject(raw) ? raw : {}, required.has(name)));
}

function fieldFor(name: string, schema: Schema, required: boolean): Field {
  const field: Field = {
    name,
    label: typeof schema.title === "string" ? schema.title : labelFor(name),
    kind: "json",
    required,
  };
  if (typeof schema.description === "string") field.description = schema.description;
  const type = schema.type;
  if (Array.isArray(schema.enum) && schema.enum.every((v) => typeof v === "string")) {
    field.kind = "select";
    field.options = schema.enum;
  } else if (type === "string") {
    if (typeof schema.pattern === "string") field.pattern = schema.pattern;
    const minLength = num(schema.minLength);
    const maxLength = num(schema.maxLength);
    if (minLength !== undefined) field.minLength = minLength;
    if (maxLength !== undefined) field.maxLength = maxLength;
    const short = field.pattern !== undefined || (maxLength !== undefined && maxLength <= 120);
    field.kind = !short && (PROSE.test(name) || (maxLength ?? 0) > 200) ? "textarea" : "text";
  } else if (type === "integer" || type === "number") {
    field.kind = type;
    const minimum = num(schema.minimum);
    const maximum = num(schema.maximum);
    if (minimum !== undefined) field.minimum = minimum;
    if (maximum !== undefined) field.maximum = maximum;
  } else if (type === "boolean") {
    field.kind = "boolean";
  } else if (type === "array" && isObject(schema.items) && schema.items.type === "string") {
    field.kind = "list";
  }
  return field;
}

/** What a person typed into one field: text, or a checkbox's state. */
export type RawValue = string | boolean;

/** The inputs the board gets, or what is wrong with each field. */
export type Collected =
  | { ok: true; inputs: Record<string, unknown> }
  | { ok: false; errors: Record<string, string> };

/**
 * Turn what was typed into the task's inputs, checking each field against
 * its schema. An empty optional field is left out, so the schema's default
 * (if any) applies on the board.
 */
export function collect(fields: readonly Field[], raw: Readonly<Record<string, RawValue | undefined>>): Collected {
  const inputs: Record<string, unknown> = {};
  const errors: Record<string, string> = {};
  for (const field of fields) {
    const value = raw[field.name];
    if (field.kind === "boolean") {
      if (value === true || field.required) inputs[field.name] = value === true;
      continue;
    }
    const text = typeof value === "string" ? value : "";
    if (text.trim() === "") {
      if (field.required) errors[field.name] = `${field.label} is required`;
      continue;
    }
    const parsed = parse(field, text);
    if ("error" in parsed) errors[field.name] = parsed.error;
    else inputs[field.name] = parsed.value;
  }
  return Object.keys(errors).length > 0 ? { ok: false, errors } : { ok: true, inputs };
}

function parse(field: Field, text: string): { value: unknown } | { error: string } {
  switch (field.kind) {
    case "text":
    case "textarea":
    case "select":
      return checkString(field, field.kind === "textarea" ? text : text.trim());
    case "integer":
    case "number": {
      const value = Number(text.trim());
      if (!Number.isFinite(value) || (field.kind === "integer" && !Number.isInteger(value))) {
        return { error: `${field.label} must be ${field.kind === "integer" ? "a whole number" : "a number"}` };
      }
      if (field.minimum !== undefined && value < field.minimum) {
        return { error: `${field.label} must be at least ${field.minimum}` };
      }
      if (field.maximum !== undefined && value > field.maximum) {
        return { error: `${field.label} must be at most ${field.maximum}` };
      }
      return { value };
    }
    case "list":
      return {
        value: text
          .split("\n")
          .map((line) => line.trim())
          .filter((line) => line !== ""),
      };
    case "json":
      try {
        return { value: JSON.parse(text) as unknown };
      } catch {
        return { error: `${field.label} must be JSON` };
      }
    case "boolean":
      return { value: text === "true" };
  }
}

function checkString(field: Field, value: string): { value: string } | { error: string } {
  if (field.options && !field.options.includes(value)) {
    return { error: `${field.label} must be one of ${field.options.join(", ")}` };
  }
  // JSON Schema counts lengths in code points, as spreading a string does.
  // eslint-disable-next-line @typescript-eslint/no-misused-spread
  const length = [...value].length;
  if (field.minLength !== undefined && length < field.minLength) {
    return { error: `${field.label} needs at least ${field.minLength} characters` };
  }
  if (field.maxLength !== undefined && length > field.maxLength) {
    return { error: `${field.label} takes at most ${field.maxLength} characters` };
  }
  if (field.pattern !== undefined) {
    let re: RegExp | undefined;
    try {
      re = new RegExp(field.pattern, "u");
    } catch {
      // A pattern JavaScript cannot read: leave the check to the board.
    }
    if (re && !re.test(value)) return { error: `${field.label} does not match ${field.pattern}` };
  }
  return { value };
}
