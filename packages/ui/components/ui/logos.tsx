import { cn } from "@/lib/utils"

type LogoProps = Omit<React.ComponentProps<"img">, "alt" | "height" | "src" | "width"> & {
  size?: number
}

/** Herald mark; swaps to the on-dark variant under `.dark`. */
export function HeraldLogo({ className, size = 32, ...props }: LogoProps) {
  const shared = cn("shrink-0 object-contain", className)
  return (
    <>
      <img
        alt="Herald"
        className={cn(shared, "dark:hidden")}
        height={size}
        src="/brand/herald-mark.svg"
        width={size}
        {...props}
      />
      <img
        alt="Herald"
        className={cn(shared, "hidden dark:block")}
        height={size}
        src="/brand/herald-mark-on-dark.svg"
        width={size}
        {...props}
      />
    </>
  )
}
