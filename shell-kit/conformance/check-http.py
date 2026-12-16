"""Validate only in memory. Never report values, URLs, user keys or schema errors containing them."""
import json
import sys

from jsonschema import Draft202012Validator, ValidationError, validators


def distinct(_validator, key, value, _schema):
    if isinstance(value, list):
        seen = set()
        for item in value:
            if isinstance(item, dict) and isinstance(item.get(key), str):
                if item[key] in seen:
                    yield ValidationError("duplicate identifier")
                seen.add(item[key])


def byte_limit(_validator, limit, value, _schema):
    if isinstance(value, str) and len(value.encode("utf-8")) > limit:
        yield ValidationError("string exceeds byte limit")


def same_keys(_validator, keys, value, _schema):
    if isinstance(value, dict) and all(isinstance(value.get(k), dict) for k in keys):
        if any(value[k].keys() != value[keys[0]].keys() for k in keys[1:]):
            yield ValidationError("mismatched keys")


Validator = validators.extend(Draft202012Validator, {
    "x-unique-by": distinct, "x-max-utf8-bytes": byte_limit, "x-same-keys": same_keys,
})


def check(document, captures, distribution):
    components = document["components"]
    for name, schema in distribution.items():
        Validator.check_schema(schema)
        validator = Validator(schema)
        for key, expected in [("examples", True), ("x-invalid-examples", False)]:
            for example in schema[key]:
                if validator.is_valid(example) != expected:
                    raise SystemExit(f"{name}: invalid {key} fixture")
    operations = {}
    for path in document["paths"].values():
        for operation in path.values():
            name = operation["operationId"]
            assert name not in operations, "duplicate operation"
            operations[name] = operation
    for name, schema in components["schemas"].items():
        Validator.check_schema(schema)
        validator = Validator({"components": components, "allOf": [schema]})
        for key, expected in [("examples", True), ("x-invalid-examples", False)]:
            for example in schema.get(key, []):
                if validator.is_valid(example) != expected:
                    raise SystemExit(f"{name}: invalid {key} fixture")
    for op in operations.values():
        for part in [op.get("requestBody", {}), *op["responses"].values()]:
            for representation in part.get("content", {}).values():
                Validator.check_schema(representation["schema"])
        for parameter in op["parameters"] if "parameters" in op else []:
            Validator.check_schema(parameter["schema"])

    failures = []
    for name, part, mime, valid, data in captures:
        operation = operations[name]
        if part == "body":
            description = operation["requestBody"]
        else:
            responses = operation["responses"]
            description = responses[part] if part in responses else responses["default"]
        schema = description["content"][mime]["schema"]
        validator = Validator({"components": components, "allOf": [schema]})
        error = next(validator.iter_errors(data), None)
        if (error is None) != valid:
            where = "/".join(map(str, error.absolute_schema_path)) if error else "unexpectedly valid"
            failures.append(f"{name} {part}: {where}")
    if failures:
        raise SystemExit("\n".join(failures))


if __name__ == "__main__":
    try:
        check(*json.load(sys.stdin))
    except Exception as error:
        raise SystemExit(f"Contract validation failed: {type(error).__name__}") from None
