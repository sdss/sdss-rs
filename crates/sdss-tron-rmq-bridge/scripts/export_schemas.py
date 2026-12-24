#!/usr/bin/env python
# /// script
# requires-python = ">=3.10"
# dependencies = ["sdss-clu", "sdss-actorkeys @ git+https://github.com/sdss/actorkeys"]
# ///

"""Exports the keywords in ``actorkeys`` to the JSON schemas used by sdss-tron-rmq-bridge.

The schemas describe the keywords as the bridge publishes them: a scalar if there is only
one value, a list if there are several, and null if there are none. The bridge does not
know the type of the values, so it infers it from the text. For example, a string sent
without quotes can be a number.
"""

from __future__ import annotations

import argparse
import inspect
import json
import pathlib
import sys

import actorkeys
from clu.legacy.types import types
from clu.legacy.types.keys import Key, KeysDictionary

SCALAR = ["string", "number", "boolean", "null"]


def convert_type(vtype) -> dict:
    """Returns the schema of one value."""

    if isinstance(vtype, (types.Enum, types.Bool, types.String)):
        # The labels can be, for example, T and F, or 0 and 1.
        schema: dict = {"type": list(SCALAR)}
    elif isinstance(vtype, (types.Float, types.Double)):
        # Not finite numbers are published as null.
        schema = {"type": ["number", "null"]}
    else:
        # Numbers in hexadecimal are published as strings.
        schema = {"type": ["integer", "null", "string"]}

    if vtype.invalid not in (None, "nan", "none") and "string" not in schema["type"]:
        # The value that indicates that it is not valid can be any text.
        schema["type"].append("string")

    if vtype.name:
        schema["title"] = vtype.name
    description = inspect.cleandoc(vtype.help) if vtype.help else ""
    if vtype.units:
        description = f"{description} [{vtype.units}]".strip()
    if description:
        schema["description"] = description
    if isinstance(vtype, types.Enum):
        schema["examples"] = list(vtype.enumLabels)
    elif isinstance(vtype, types.Bool):
        schema["examples"] = [vtype.falseValue, vtype.trueValue]
    return schema


def convert_key(key: Key) -> dict:
    """Returns the schema of a keyword."""

    items: list[dict] = []
    repeated = None
    for vtype in key.typedValues.vtypes:
        if isinstance(vtype, types.RepeatedValueType):
            repeated = convert_type(vtype.vtype)
            items += [repeated] * vtype.minRepeat
        elif isinstance(vtype, types.CompoundValueType):
            items += [convert_type(subtype) for subtype in vtype.vtypes]
        else:
            items.append(convert_type(vtype))

    n_min, n_max = key.typedValues.minVals, key.typedValues.maxVals
    options: list[dict] = []
    if n_min == 0:
        options.append({"type": "null"})
    if n_min <= 1 and n_max != 0:
        options.append(items[0] if items else repeated)  # type: ignore
    if n_max is None or n_max > 1:
        array: dict = {"type": "array", "minItems": max(n_min, 2)}
        if n_max is not None:
            array["maxItems"] = n_max
        if repeated and all(item == repeated for item in items):
            array["items"] = repeated
        else:
            array["items"] = items
            if repeated:
                array["additionalItems"] = repeated
        options.append(array)

    schema = dict(options[0]) if len(options) == 1 else {"anyOf": options}
    if key.help:
        # Replaces the description of the value, if there is only one.
        schema["description"] = " ".join(key.help.split())
    return schema


def convert(name: str) -> dict:
    """Returns the schema of an actor."""

    properties = {}
    for key in KeysDictionary.load(name).keys.values():
        # The same keyword can be defined several times with different values.
        schema = convert_key(key)
        if key.name in properties:
            schema = {"anyOf": [properties[key.name], schema]}
        properties[key.name] = schema
    return {
        "$schema": "http://json-schema.org/draft-07/schema#",
        "title": name,
        "type": "object",
        "properties": properties,
        "additionalProperties": True,
    }


def main():
    parser = argparse.ArgumentParser(description=(__doc__ or "").split("\n")[0])
    parser.add_argument("output", type=pathlib.Path, help="directory for the schemas")
    parser.add_argument("actors", nargs="*", help="all the actors by default")
    args = parser.parse_args()

    actors = args.actors
    if not actors:
        path = pathlib.Path(actorkeys.__path__[0])
        actors = sorted(p.stem for p in path.glob("*.py") if p.stem != "__init__")

    args.output.mkdir(parents=True, exist_ok=True)
    failed = False
    for actor in actors:
        try:
            schema = convert(actor)
        except Exception as error:  # noqa: BLE001
            print(f"{actor}: {error}", file=sys.stderr)
            failed = True
            continue
        text = json.dumps(schema, indent=2, ensure_ascii=False)
        (args.output / f"{actor}.json").write_text(text + "\n", encoding="utf-8")
    sys.exit(failed)


if __name__ == "__main__":
    main()
