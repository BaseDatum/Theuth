import { StrictMode } from 'react'
import { createRoot } from 'react-dom/client'
import './styles.css'
import { McpJsonRenderApp } from './McpJsonRenderApp'

const root = document.getElementById('root')
if (root) {
  createRoot(root).render(
    <StrictMode>
      <McpJsonRenderApp />
    </StrictMode>,
  )
}
