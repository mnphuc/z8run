# Google Sheets: read cell values

The Google Sheets node calls the official [spreadsheets.values.get API](https://developers.google.com/workspace/sheets/api/reference/rest/v4/spreadsheets.values/get). It does not edit spreadsheets or call any destination other than `https://sheets.googleapis.com`.

1. Obtain a Google OAuth access token outside z8run, scoped to `https://www.googleapis.com/auth/spreadsheets.readonly` and authorized to access the spreadsheet.
2. Store the token in the z8run Vault and enter its reference (for example, `vault:google-sheets-read`) in the node. Canvas saves and imports reject inline token values.
3. Enter the spreadsheet ID and a literal A1 or R1C1 range (for example, `Sheet1!A1:B20`). Fields are fixed, not evaluated from incoming workflow data.
4. Connect **Rows** and **Error** to the next nodes. Rows are returned as `{ range, majorDimension: "ROWS", values }`; `values` is an array of rows and is empty when the API omits it.

Formatted values are the default. Select unformatted values to retain primitive cell types, or formulas to read their text. The node reads up to 1 MiB; use a smaller range if the response exceeds the limit. It does not follow redirects or expose raw Google error messages. Token sign-in, automatic refresh, service-account authorization, and writes are not supported. Update the Vault value when the access token expires.
