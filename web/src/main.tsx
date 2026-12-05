import { StrictMode } from "react";
import { createRoot } from "react-dom/client";
import "./theme.css";
import { SendBar } from "./SendBar";

function App() {
  return (
    <>
      <main>
        <h1>tidepool</h1>
      </main>
      <SendBar />
    </>
  );
}

createRoot(document.getElementById("root")!).render(
  <StrictMode>
    <App />
  </StrictMode>,
);
