import { StrictMode } from "react";
import { createRoot } from "react-dom/client";
import "./theme.css";

function App() {
  return (
    <main>
      <h1>tidepool</h1>
      <p className="muted">Placeholder page.</p>
    </main>
  );
}

createRoot(document.getElementById("root")!).render(
  <StrictMode>
    <App />
  </StrictMode>,
);
