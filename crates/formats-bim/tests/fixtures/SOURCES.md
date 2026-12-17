# Test fixtures

All files are unmodified copies from buildingSMART's official sample files,
https://github.com/buildingSMART/Sample-Test-Files (branch `main`).
Licence: Creative Commons Attribution 4.0 International (CC BY 4.0),
© buildingSMART International Ltd.

| File | Schema | Origin path in the repository |
|---|---|---|
| `ifc2x3-building-architecture.ifc` | IFC2X3 | `IFC 2.3.0.1 (IFC 2x3 TC1)/Simple-Scene/Building-Architecture.ifc` |
| `ifc4-building-architecture.ifc` | IFC4 | `IFC 4.0.2.1 (IFC 4 ADD2 TC1)/Simple-Scene/Building-Architecture.ifc` |
| `ifc4-building-hvac.ifc` | IFC4 | `IFC 4.0.2.1 (IFC 4 ADD2 TC1)/Simple-Scene/Building-Hvac.ifc` |
| `ifc4-wall-with-opening-and-window.ifc` | IFC4 | `IFC 4.0.2.1 (IFC 4 ADD2 TC1)/ISO Spec - ReferenceView_V1.2/wall-with-opening-and-window.ifc` |
| `ifc43-building-architecture.ifc` | IFC4X3_ADD2 | `IFC 4.3.2.0 (IFC 4.3 ADD2)/Simple-Scene/Building-Architecture.ifc` |

## ifcJSON and ifcXML

| File | Encoding | Origin | Licence |
|---|---|---|---|
| `ifcjson-hello-wall-with-door.json` | ifcJSON, IFC2X3 | https://github.com/buildingSMART/ifcJSON `Samples/IFC_2x3/7m900_tue_hello_wall_with_door.json` | MIT |
| `ifcjson-column-extruded-solid.json` | ifcJSON, IFC4 | https://github.com/buildingSMART/ifcJSON `Samples/IFC_4.0/BuildingSMARTSpec/column-extruded-solid.json` | MIT |
| `ifcxml-surface-member.ifcxml` | ifcXML, IFC4 ADD2 | https://github.com/GeometryGym/GeometryGymIFCExamples `ConsoleCreateSurfaceMember/surfaceMember.ifcxml` | MIT |

Not committed (their repositories state no licence for them); the tests that use
them skip when the files are absent from `/tmp/fmt-bim-ifcx/`:
- IFC5 / IFCX: `hello-wall.ifcx`, `Building-Architecture.ifcx` from https://github.com/buildingSMART/IFC5-development `examples/`.
- ifcXML: `wwow.ifcxml` = `wall-with-opening-and-window.ifcxml` from https://github.com/IfcOpenShell/files.
