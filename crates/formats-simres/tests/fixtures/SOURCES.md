# Test fixtures

| File | Origin | Licence |
|---|---|---|
| `exodus/disk_out_ref.ex2` | ParaView/VTK sample `disk_out_ref.ex2`, via pyvista/vtk-data: https://github.com/pyvista/vtk-data/blob/master/Data/disk_out_ref.ex2 (netCDF classic) | VTK data, BSD-3-Clause; repository Apache-2.0 |
| `exodus/biplane_rms_pressure_bs.exo` | pyvista/vtk-data: https://github.com/pyvista/vtk-data/blob/master/Data/biplane_rms_pressure_bs.exo (netCDF-4/HDF5) | Apache-2.0 |
| `exodus/box-noglom.ex2` | pyvista/vtk-data: https://github.com/pyvista/vtk-data/blob/master/Data/box-noglom.ex2 (netCDF 64-bit offset) | Apache-2.0 |
| `exodus/simple_diffusion_out.e` | MOOSE test gold file: https://github.com/idaholab/moose/blob/master/test/tests/kernels/simple_diffusion/gold/simple_diffusion_out.e | LGPL-2.1 |
| `exodus/simple_transient_diffusion_out.e` | MOOSE test gold file: https://github.com/idaholab/moose/blob/master/test/tests/kernels/simple_transient_diffusion/gold/simple_transient_diffusion_out.e | LGPL-2.1 |
| `cgns/sqnz_s.hdf.cgns.gz` | CGNS example files (Marc Poinot, 12-block structured constricting channel, HDF5): https://cgns.github.io/cgns-archives/CGNSFiles/Poinot/sqnz_s.hdf.cgns.gz (stored gzip-compressed as published) | Published by the CGNS project as public example data (CGNS is zlib-licensed); no separate licence stated |
| `openfoam/cavity/` | OpenFOAM `icoFoam/cavity` tutorial run (ASCII), via pyvista/vtk-data `OpenFOAM.zip`: https://github.com/pyvista/vtk-data/blob/master/Data/OpenFOAM.zip | Apache-2.0 (repository); tutorial content from OpenFOAM, GPL-3.0 |
| `openfoam/bin_box/` | fluidfoam test case (binary polyMesh and fields): https://github.com/fluiddyn/fluidfoam/tree/master/output_samples/bin (`constant/polyMesh`, `0/{U,alpha,Taus,sigma}`, `par1/system/controlDict`) | GPL-3.0 |

Larger samples used when present (tests skip otherwise), downloaded to `/tmp/simres-dl/` from
https://cgns.github.io/cgns-archives/CGNSFiles/: `Bruce/yf17_hdf5.cgns.gz` (unstructured with solution),
`Chris/bump_hdf5.cgns.gz` (structured, cell-centred solution), `Chris/multi_hdf5.cgns.gz` (4 blocks), gunzipped.
