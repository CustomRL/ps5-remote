//! `ps5-remote setup`: first-run setup in a console window, for people who don't
//! use the command line. PSN sign-in (which also finds the account ID that
//! pairing needs), then pairing with the PIN the PS5 shows. The desktop launcher
//! opens it when this PC isn't paired yet.

use crate::psn::{self, Psn};
use std::error::Error;
use std::io::{self, BufRead};

pub fn run() -> Result<(), Box<dyn Error>> {
    let result = steps();
    // The window closes when setup ends, so wait until the message has been read.
    match &result {
        Ok(()) => println!("\nAll set. Press Enter to start playing."),
        Err(e) => println!("\n{e}\n\nPress Enter to close, then open PS5 Remote again to retry."),
    }
    read_line()?;
    result
}

fn read_line() -> io::Result<String> {
    let mut line = String::new();
    io::stdin().lock().read_line(&mut line)?;
    Ok(line)
}

fn steps() -> Result<(), Box<dyn Error>> {
    println!(
        "PS5 Remote setup\n\n\
         The PS5 must be on (not in rest mode), on the same network as this PC, with\n\
         Settings > System > Remote Play > Enable Remote Play switched on.\n\n\
         Step 1 of 2: sign in to PSN with the account you use on the PS5."
    );
    // A saved sign-in that has expired counts as none.
    let psn = match Psn::sign_in().ok().flatten() {
        Some(psn) => {
            println!("Already signed in.");
            psn
        }
        None => {
            println!(
                "  1. In your web browser, sign in at https://www.playstation.com\n  \
                 2. Then open https://ca.account.sony.com/api/v1/ssocookie\n  \
                 3. Copy everything on that page (Ctrl+A, then Ctrl+C), then press Enter here."
            );
            read_line()?;
            psn::login()?;
            Psn::sign_in()?.ok_or("The PSN sign-in wasn't saved.")?
        }
    };
    let account_id = psn.account_id()?;

    println!(
        "\nStep 2 of 2: link this PC to the PS5.\n  \
         On the PS5: Settings > System > Remote Play > Link Device.\n  \
         Type the 8-digit number it shows, then press Enter:"
    );
    let line = read_line()?;
    let pin = crate::parse_pin(&[line.trim()]).ok_or("That isn't the 8-digit number from the Link Device screen.")?;
    crate::pair(pin, &account_id)
}
