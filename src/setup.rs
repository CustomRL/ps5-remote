//! `ps5-remote setup`: first-run setup in a console window, for people who don't
//! use the command line. PSN sign-in (which also finds the account ID that
//! pairing needs), then pairing with the PIN the PS5 shows. Each step can be
//! retried in place. The desktop launcher opens it when this PC isn't paired yet.

use crate::psn::{self, Psn};
use std::error::Error;
use std::io::{self, BufRead};

/// Exits with status 1 if setup didn't finish, after the user has read why.
pub fn run() -> Result<(), Box<dyn Error>> {
    let result = steps();
    // The window closes when setup ends, so wait until the message has been read.
    match &result {
        Ok(()) => println!("\nAll set. Press Enter to start playing."),
        Err(e) => println!("\n{e}\n\nPress Enter to close, then open PS5 Remote again to retry."),
    }
    let _ = read_line();
    if result.is_err() {
        std::process::exit(1); // already shown; main would print it again
    }
    Ok(())
}

fn read_line() -> io::Result<String> {
    let mut line = String::new();
    if io::stdin().lock().read_line(&mut line)? == 0 {
        return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "Setup needs someone to type in its window."));
    }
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
            loop {
                read_line()?;
                match psn::login() {
                    Ok(()) => break,
                    Err(e) => println!("{e}\nCopy the page again, then press Enter."),
                }
            }
            Psn::sign_in()?.ok_or("The PSN sign-in wasn't saved.")?
        }
    };
    let account_id = psn.account_id()?;

    println!(
        "\nStep 2 of 2: link this PC to the PS5.\n  \
         On the PS5: Settings > System > Remote Play > Link Device.\n  \
         Type the 8-digit number it shows, then press Enter.\n  \
         If Windows Firewall asks about ps5-remote, click \"Allow\": the PS5's replies need it."
    );
    loop {
        let line = read_line()?;
        let Some(pin) = crate::parse_pin(&[line.trim()]) else {
            println!("That isn't the 8-digit number from the Link Device screen. Type it again:");
            continue;
        };
        match crate::pair(pin, &account_id) {
            Ok(()) => return Ok(()),
            Err(e) => println!("{e}\nType the number again (the PS5 may show a new one), then press Enter:"),
        }
    }
}
