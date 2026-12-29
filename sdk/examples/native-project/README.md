# Build a native BG3 package

Run these commands in this directory with GateKit Manager on PATH.
The only inputs are gatekit.toml and the included status definition.
This packaging fixture defines a status without applying it to any character.

~~~text
gatekit validate gatekit.toml
gatekit package --target both
~~~

GateKit writes a standalone PAK and a GKM in dist. Both use the same
module UUID, generated `Mods/<folder>/meta.lsx` and native paths
relative to Data/BG3. No crate or compiler is required. For your own
project, choose a permanent publisher/package ID, module folder, UUID and
unique status name. Match the folder in Public to the declared module
folder, including its UUID suffix. The example uses module version
1.0.0.8. Omit version64 to derive the module version from the package.

The default targets are declared in `[content]`. Use --target gkm or
--target pak to build just one. A standalone PAK cannot run GateKit
code, apply resource patches or enforce GateKit dependencies. Export
fails if any of these features would be lost. Only declare a feature
optional when the native module works independently. For example,
pak_optional = ["runtime", "resources"] permits omitting an optional
entry point and custom resources. Other categories are "dependencies",
"prepare" and "deployment". Check omitted in the command result.

For a mixed project, put TOML records under `Data/<directory>` using a
directory declared by the schema owner. Resolve ambiguous directories
under [content.directories] by assigning the directory name to a full
resource type ID or to "BG3" for native files.

To import a single-part, non-solid v18 PAK, substitute its path for
source.pak. To unpack a GKM, substitute its path for source.gkm. Choose
new destination directories.

~~~text
gatekit import-pak source.pak imported --id example/lanterns
gatekit unpack source.gkm editable
gatekit --project editable/gatekit.toml package
~~~

Import preserves the entire PAK as package/content.pak. Its module
metadata stays inside the archive. For editable module metadata, supply
a project-relative template in [[content.modules]] instead of supplying
the same native path twice. The template must match the module UUID and
folder. GateKit updates existing Name, Author, Description and Version64
values while retaining extension nodes and dependencies.

Unpacking restores native files, package assets, schemas and operations.
Compiled code stays compiled. Source comments and original authoring
files for converted assets cannot be recovered from these outputs.
