import type { NextConfig } from "next";

const config: NextConfig = {
  output: "export",
  images: { unoptimized: true },
  poweredByHeader: false,
  experimental: {
    optimizePackageImports: ["lucide-react", "@base-ui/react", "@dnd-kit/core", "@radix-ui/react-progress"],
  },
  env: {
    NEXT_PUBLIC_SUONELO_PLATFORM:
      process.env.NEXT_PUBLIC_SUONELO_PLATFORM ?? process.platform,
  },
};

export default config;
