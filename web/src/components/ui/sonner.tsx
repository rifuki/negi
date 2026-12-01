import { Toaster as Sonner, type ToasterProps } from "sonner"
import { useResolvedTheme } from "@/lib/theme"
import { CheckCircleIcon, InfoIcon, WarningIcon, XCircleIcon } from "@phosphor-icons/react"

const Toaster = (props: ToasterProps) => (
  <Sonner
    theme={useResolvedTheme()}
    // At the top: the bottom of a pane is where the keys and the typing are.
    position="top-center"
    offset={{ top: "max(12px, var(--safe-top))" }}
    mobileOffset={{ top: "max(12px, var(--safe-top))" }}
    // Swiped up or sideways on a phone, or the X on a desktop, where nobody swipes.
    closeButton
    swipeDirections={["top", "left", "right"]}
    icons={{
      success: <CheckCircleIcon weight="fill" className="size-5" />,
      info: <InfoIcon weight="fill" className="size-5" />,
      warning: <WarningIcon weight="fill" className="size-5" />,
      error: <XCircleIcon weight="fill" className="size-5" />,
    }}
    toastOptions={{
      classNames: {
        // A card, not a pill: a title, and a line under it saying what happened next.
        toast: "!rounded-lg !border !border-border !bg-popover !text-popover-foreground !py-3 !pr-12 !pl-4 !gap-3 !font-sans !shadow-[0_16px_48px_rgb(0_0_0/0.22)]",
        title: "!text-sm !font-semibold !leading-tight",
        description: "!text-xs !font-medium !text-muted-foreground !leading-snug",
        icon: "!m-0 !size-9 !shrink-0",
        closeButton:
          "!top-1/2 !right-2.5 !left-auto !size-8 !-translate-y-1/2 !transform-none !rounded-full !border-0 !bg-transparent !text-muted-foreground hover:!bg-soft hover:!text-foreground [&_svg]:!size-4",
      },
    }}
    {...props}
  />
)

export { Toaster }
