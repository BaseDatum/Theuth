/**
 * Lightweight public barrel for `components/model3d`.
 * Deliberately excludes `StageCanvas` and `useModel` so importing `Model3DView` or pure helpers
 * never statically pulls `three`, `@react-three/fiber`, or `@react-three/drei`.
 * Lazy 3D views (including P3's `Scene3DView`) import `./StageCanvas` directly.
 */

export { Model3DView, type Model3DViewProps } from './Model3DView'
export * from './camera'
export * from './measure'
export * from './theme'
export * from './fallback'
export * from './rpc'
