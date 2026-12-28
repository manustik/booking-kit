ALTER TABLE holds ADD COLUMN quote TEXT CHECK (quote IS NULL OR json_valid(quote));
ALTER TABLE bookings ADD COLUMN quote TEXT CHECK (quote IS NULL OR json_valid(quote));
