// Error code -> user-facing text, in Bangla and English. The backend sends
// stable codes (and `details` for a few); the wording lives here.

export type Lang = "bn" | "en";
type Details = Record<string, unknown> | undefined;
type Text = string | ((d: Details) => string);
interface Entry {
  bn: Text;
  en: Text;
}

const num = (d: Details, key: string): string => {
  const v = d?.[key];
  return typeof v === "number" || typeof v === "string" ? String(v) : "?";
};

/** Bytes as MiB with one decimal, e.g. 26214400 -> "25 MiB". */
export function formatBytes(n: number): string {
  if (n >= 1024 * 1024) return `${Math.round((n / 1024 / 1024) * 10) / 10} MiB`;
  if (n >= 1024) return `${Math.round(n / 1024)} KiB`;
  return `${n} B`;
}

const ENTRIES: Record<string, Entry> = {
  UNAUTHORIZED: {
    bn: "আপনার সেশনের মেয়াদ শেষ হয়েছে। অনুগ্রহ করে আবার লগইন করুন।",
    en: "Your session has expired. Please sign in again.",
  },
  INVALID_CREDENTIALS: {
    bn: "ব্যবহারকারীর নাম বা পাসওয়ার্ড সঠিক নয়।",
    en: "Incorrect username or password.",
  },
  RATE_LIMITED: {
    bn: "অনেক বেশি চেষ্টা করা হয়েছে। কিছুক্ষণ পরে আবার চেষ্টা করুন।",
    en: "Too many attempts. Please try again in a little while.",
  },
  FORBIDDEN: {
    bn: "এই কাজটি করার অনুমতি আপনার নেই।",
    en: "You do not have permission to do this.",
  },
  CSRF_FAILED: {
    bn: "অনুরোধটি যাচাই করা যায়নি। পাতাটি রিলোড করে আবার চেষ্টা করুন।",
    en: "The request could not be verified. Reload the page and try again.",
  },
  NOT_FOUND: { bn: "খুঁজে পাওয়া যায়নি।", en: "Not found." },
  JOB_NOT_FOUND: { bn: "কাজটি খুঁজে পাওয়া যায়নি।", en: "Job not found." },
  PAYLOAD_TOO_LARGE: {
    bn: (d) =>
      typeof d?.maxUploadBytes === "number"
        ? `ফাইলটি অনেক বড়। সর্বোচ্চ ${formatBytes(d.maxUploadBytes)} গ্রহণযোগ্য।`
        : "ফাইলটি অনেক বড়।",
    en: (d) =>
      typeof d?.maxUploadBytes === "number"
        ? `The file is too large. The maximum is ${formatBytes(d.maxUploadBytes)}.`
        : "The file is too large.",
  },
  UNSUPPORTED_MEDIA_TYPE: {
    bn: "শুধু PDF, PNG, JPEG ও TIFF ফাইল গ্রহণযোগ্য।",
    en: "Only PDF, PNG, JPEG and TIFF files are accepted.",
  },
  PAGE_LIMIT_EXCEEDED: {
    bn: (d) => `নথিতে ${num(d, "pages")} পৃষ্ঠা আছে, কিন্তু সর্বোচ্চ ${num(d, "maxPages")} পৃষ্ঠা গ্রহণযোগ্য।`,
    en: (d) => `The document has ${num(d, "pages")} pages; the maximum is ${num(d, "maxPages")}.`,
  },
  IMAGE_TOO_LARGE: {
    bn: "ছবির মাত্রা অনেক বড়। ছোট রেজোলিউশনের ছবি দিন।",
    en: "The image dimensions are too large. Use a lower resolution.",
  },
  DOCUMENT_UNREADABLE: {
    bn: "ফাইলটি পড়া যায়নি। ফাইলটি নষ্ট হতে পারে।",
    en: "The file could not be read. It may be damaged.",
  },
  DOCUMENT_ENCRYPTED: {
    bn: "পাসওয়ার্ড দিয়ে সুরক্ষিত PDF গ্রহণযোগ্য নয়।",
    en: "Password-protected PDFs are not supported.",
  },
  TOO_MANY_ACTIVE_JOBS: {
    bn: "আপনার অনেকগুলো কাজ চলছে। একটি শেষ হলে আবার চেষ্টা করুন।",
    en: "You have too many jobs in progress. Wait for one to finish.",
  },
  BUSY: {
    bn: "সেবাটি এখন ব্যস্ত। কিছুক্ষণ পরে আবার চেষ্টা করুন।",
    en: "The service is busy. Please try again shortly.",
  },
  JOB_NOT_COMPLETED: { bn: "কাজটি এখনো শেষ হয়নি।", en: "The job has not finished yet." },
  UNSUPPORTED_FORMAT: { bn: "ফরম্যাটটি সমর্থিত নয়।", en: "That format is not supported." },
  RESULT_UNAVAILABLE: {
    bn: "ফলাফলটি আর পাওয়া যাচ্ছে না। নথিটি আবার জমা দিন।",
    en: "The result is no longer available. Submit the document again.",
  },
  GATEWAY_UNAVAILABLE: {
    bn: "ওসিআর সেবা এখন পাওয়া যাচ্ছে না। পরে আবার চেষ্টা করুন।",
    en: "The OCR service is unavailable right now. Try again later.",
  },
  GATEWAY_AUTH_FAILED: {
    bn: "ওসিআর সেবার সাথে সংযোগে সমস্যা হয়েছে। প্রশাসককে জানান।",
    en: "There is a problem connecting to the OCR service. Tell an administrator.",
  },
  GATEWAY_BAD_RESPONSE: {
    bn: "ওসিআর সেবা থেকে অপ্রত্যাশিত উত্তর এসেছে।",
    en: "The OCR service returned an unexpected response.",
  },
  GATEWAY_UPLOAD_UNCERTAIN: {
    bn: "আপলোড সফল হয়েছে কি না নিশ্চিত নয়। নথিটি আবার জমা দিন।",
    en: "It is unclear whether the upload succeeded. Submit the document again.",
  },
  GATEWAY_TIMEOUT: {
    bn: "ওসিআর প্রক্রিয়া নির্ধারিত সময়ের মধ্যে শেষ হয়নি।",
    en: "OCR did not finish in time.",
  },
  GATEWAY_OCR_FAILED: { bn: "ওসিআর প্রক্রিয়া ব্যর্থ হয়েছে।", en: "OCR processing failed." },
  WEAK_PASSWORD: {
    bn: "পাসওয়ার্ডটি দুর্বল। কমপক্ষে ১২ অক্ষরের একটি অনন্য পাসওয়ার্ড দিন।",
    en: "That password is too weak. Use a unique password of at least 12 characters.",
  },
  LAST_ADMIN: {
    bn: "শেষ সক্রিয় অ্যাডমিনকে নিষ্ক্রিয় বা সাধারণ ব্যবহারকারী করা যাবে না।",
    en: "The last active admin cannot be disabled or demoted.",
  },
  CONFLICT: { bn: "অনুরোধটি বর্তমান অবস্থার সাথে সাংঘর্ষিক।", en: "The request conflicts with the current state." },
  VALIDATION_FAILED: { bn: "দেওয়া তথ্য সঠিক নয়।", en: "The information provided is not valid." },
  BAD_REQUEST: { bn: "অনুরোধটি সঠিক নয়।", en: "The request is not valid." },
  INTERNAL_ERROR: {
    bn: "একটি অভ্যন্তরীণ ত্রুটি হয়েছে। আবার চেষ্টা করুন।",
    en: "An internal error occurred. Please try again.",
  },
  NETWORK_ERROR: {
    bn: "সার্ভারের সাথে যোগাযোগ করা যাচ্ছে না। আপনার সংযোগ পরীক্ষা করুন।",
    en: "Cannot reach the server. Check your connection.",
  },
  CLIENT_FILE_TOO_LARGE: {
    bn: (d) => `ফাইলটি অনেক বড়। সর্বোচ্চ ${formatBytes(Number(d?.maxUploadBytes ?? 0))} গ্রহণযোগ্য।`,
    en: (d) => `The file is too large. The maximum is ${formatBytes(Number(d?.maxUploadBytes ?? 0))}.`,
  },
};

const FALLBACK: Entry = {
  bn: "কিছু একটা ভুল হয়েছে। আবার চেষ্টা করুন।",
  en: "Something went wrong. Please try again.",
};

/** The text for an error `code`, interpolating `details` where the message uses them. */
export function errorMessage(code: string, lang: Lang = "bn", details?: Details): string {
  const text = (ENTRIES[code] ?? FALLBACK)[lang];
  return typeof text === "function" ? text(details) : text;
}

export function knownCodes(): string[] {
  return Object.keys(ENTRIES);
}
