/**
 * The two pictures of the READMEs: the website's window and phone frames around
 * the product tour's shots, on a transparent page. Laid out at the size the
 * website shows them in and zoomed to the picture's. The styles are inline: the
 * production stylesheet is not built from this folder.
 */
import { type CSSProperties, useEffect } from "react";
import { AppWindow, IPhone, ProductShot } from "@/features/landing/product-tour";

const SHADOW = "0 12px 40px rgb(0 0 0 / 0.22)";

export function ReadmePicture({ picture }: { picture: "readme-app" | "readme-phone" }) {
  useEffect(() => {
    for (const el of [document.documentElement, document.body]) el.style.setProperty("background", "transparent", "important");
  }, []);
  const page: CSSProperties = { position: "fixed", inset: 0, display: "flex", alignItems: "flex-start" };
  if (picture === "readme-app") {
    return (
      <div data-readme-frame="" style={{ ...page, zoom: 1.485, padding: "8px 33px" }}>
        <div style={{ width: "100%", borderRadius: 8, boxShadow: SHADOW }}>
          <AppWindow>
            <ProductShot shot="app-session" alt="" eager width={2560} height={1600} />
          </AppWindow>
        </div>
      </div>
    );
  }
  return (
    <div data-readme-frame="" style={{ ...page, zoom: 1.44, gap: 43, padding: "8px 29px" }}>
      {["phone-needs-you", "phone-session"].map((shot) => (
        <IPhone key={shot} className="w-full">
          <ProductShot shot={shot} alt="" eager width={640} height={1386} />
        </IPhone>
      ))}
    </div>
  );
}
